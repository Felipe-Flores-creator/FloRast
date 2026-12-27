// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Detecta árboles con los pesos de DeepForest en Rust (FloRast) y mide
//! precisión y exhaustividad contra cajas de verdad (los rectángulos que
//! encierran las copas delineadas a mano).
//!
//! Uso: `detect_trees <config.json>`. Ver la prueba 05 de `FloRast_pruebas`.
//! Escribe en `out`: `{imagen}.geojson`, `detecciones.json` (cajas en
//! píxeles, para compararlas con DeepForest en Python), `verdad.json` y `metricas.json`.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use florast_core::{BlockSource, CancelToken, ComputePool, MemoryBudget, SourceCtx, TileCache, Window};
use florast_io::{CogSource, StoreOptions};
use florast_ml::{DetectOptions, Detection, Labels, RetinaNetModel, match_boxes, to_geojson};
use florast_vector::Layer;
use serde::{Deserialize, Serialize};

type R<T> = Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
struct Image {
    name: String,
    raster: PathBuf,
    labels: PathBuf,
}

#[derive(Deserialize)]
struct Config {
    images: Vec<Image>,
    model: PathBuf,
    out: PathBuf,
    #[serde(default = "iou")]
    iou: f32,
    #[serde(default = "mem")]
    memory_mib: u64,
}

fn iou() -> f32 {
    0.4
}

fn mem() -> u64 {
    2048
}

#[derive(Serialize)]
struct PerImage {
    name: String,
    truth: usize,
    detected: usize,
    tp: usize,
    fp: usize,
    fn_: usize,
    precision: Option<f64>,
    recall: Option<f64>,
    seconds: f64,
}

#[derive(Serialize)]
struct Summary {
    model: String,
    params: usize,
    options: String,
    iou: f32,
    tp: usize,
    fp: usize,
    fn_: usize,
    precision: Option<f64>,
    recall: Option<f64>,
    seconds_total: f64,
    load_seconds: f64,
    budget_peak_mib: f64,
    rss_peak_mib: f64,
    per_image: Vec<PerImage>,
}

fn rss_mib() -> f64 {
    let Ok(pid) = sysinfo::get_current_pid() else {
        return f64::NAN;
    };
    let Ok(mut sys) = sysinfo::System::new() else {
        return f64::NAN;
    };
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid)
        .map(|p| p.memory() as f64 / (1u64 << 20) as f64)
        .unwrap_or(f64::NAN)
}

fn ratio(a: usize, b: usize) -> Option<f64> {
    (b > 0).then(|| a as f64 / b as f64)
}

fn main() -> R<()> {
    let cfg_path = std::env::args()
        .nth(1)
        .ok_or("uso: detect_trees <config.json>")?;
    let cfg: Config = serde_json::from_reader(File::open(&cfg_path)?)?;
    let base = Path::new(&cfg_path).parent().unwrap_or(Path::new("."));
    let at = |p: &Path| if p.is_absolute() { p.to_path_buf() } else { base.join(p) };
    let out = at(&cfg.out);
    std::fs::create_dir_all(&out)?;

    // Pico de RSS muestreado cada 50 ms en otro hilo.
    let peak = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let sampler = {
        let (p, s) = (Arc::clone(&peak), Arc::clone(&stop));
        std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                let v = rss_mib();
                if v.is_finite() {
                    p.fetch_max((v * 1024.0) as u64, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })
    };

    let t_load = Instant::now();
    let model = RetinaNetModel::load_safetensors(1, at(&cfg.model))?;
    let load_seconds = t_load.elapsed().as_secs_f64();
    println!("modelo: {} parámetros, cargado en {load_seconds:.1} s", model.num_params());

    let rt = tokio::runtime::Runtime::new()?;
    let budget = MemoryBudget::new(cfg.memory_mib << 20);
    let cache = TileCache::new(&budget, 0);
    let compute = ComputePool::inline();
    let ctx = SourceCtx {
        cache: &cache,
        compute: &compute,
        budget: &budget,
    };
    let opts = DetectOptions::default();
    let (mut tp, mut fp, mut fn_) = (0, 0, 0);
    let mut per_image = Vec::new();
    let mut boxes = BTreeMap::new();
    let mut truths = BTreeMap::new();
    let t0 = Instant::now();
    for im in &cfg.images {
        let path = at(&im.raster);
        let src = rt.block_on(CogSource::open(
            path.to_str().ok_or("ruta no UTF-8")?,
            &StoreOptions::default(),
        ))?;
        let spec = src.spec().clone();
        let layer = Layer::read(at(&im.labels))?;
        let labels = Labels::new(&layer, &spec, None, None)?;
        let truth: Vec<Detection> = labels
            .boxes(Window::new(0, 0, spec.width, spec.height), 0.0)
            .iter()
            .map(|b| Detection {
                x0: b.x0,
                y0: b.y0,
                x1: b.x1,
                y1: b.y1,
                score: 1.0,
                class: 0,
            })
            .collect();
        let ti = Instant::now();
        let det = rt.block_on(model.detect_raster(&src, &opts, &ctx, &CancelToken::new()))?;
        let seconds = ti.elapsed().as_secs_f64();
        let (a, b, c) = match_boxes(&det, &truth, cfg.iou);
        tp += a;
        fp += b;
        fn_ += c;
        println!(
            "{:40} verdad {:3}  detectados {:3}  aciertos {:3}  {:.1} s",
            im.name,
            truth.len(),
            det.len(),
            a,
            seconds
        );
        std::fs::write(
            out.join(format!("{}.geojson", im.name)),
            to_geojson(&det, &spec.transform, &spec.crs, &["arbol".into()]),
        )?;
        boxes.insert(
            im.name.clone(),
            det.iter()
                .map(|d| [d.x0, d.y0, d.x1, d.y1, d.score])
                .collect::<Vec<_>>(),
        );
        truths.insert(
            im.name.clone(),
            truth
                .iter()
                .map(|d| [d.x0, d.y0, d.x1, d.y1])
                .collect::<Vec<_>>(),
        );
        per_image.push(PerImage {
            name: im.name.clone(),
            truth: truth.len(),
            detected: det.len(),
            tp: a,
            fp: b,
            fn_: c,
            precision: ratio(a, a + b),
            recall: ratio(a, a + c),
            seconds,
        });
    }
    let seconds_total = t0.elapsed().as_secs_f64();
    stop.store(true, Ordering::Relaxed);
    let _ = sampler.join();
    serde_json::to_writer(File::create(out.join("detecciones.json"))?, &boxes)?;
    serde_json::to_writer(File::create(out.join("verdad.json"))?, &truths)?;
    let s = Summary {
        model: "DeepForest weecology/deepforest-tree (RetinaNet ResNet-50 FPN, MIT)".into(),
        params: model.num_params(),
        options: format!("{opts:?}"),
        iou: cfg.iou,
        tp,
        fp,
        fn_,
        precision: ratio(tp, tp + fp),
        recall: ratio(tp, tp + fn_),
        seconds_total,
        load_seconds,
        budget_peak_mib: budget.peak() as f64 / (1u64 << 20) as f64,
        rss_peak_mib: peak.load(Ordering::Relaxed) as f64 / 1024.0,
        per_image,
    };
    serde_json::to_writer_pretty(File::create(out.join("metricas.json"))?, &s)?;
    let msg = format!(
        "FloRast+DeepForest: precisión {:?}, exhaustividad {:?} (IoU {}); {:.0} s; RSS pico {:.0} MiB",
        s.precision, s.recall, s.iou, s.seconds_total, s.rss_peak_mib
    );
    println!("{msg}");
    if std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
        println!("::notice title=detect_trees::{msg}");
    }
    Ok(())
}
