// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Entrena una U-Net de segmentación (simple, o con encoder ResNet-18/34
//! partiendo de pesos preentrenados de torchvision) con rásteres reales y etiquetas
//! GeoJSON, la evalúa en imágenes de prueba que no vio, y la compara con una
//! línea base sin entrenamiento (índice de verde ExG con umbral de Otsu).
//!
//! Uso: `train_segmenter <config.json>`. Ver la prueba 04 de
//! `FloRast_pruebas`, que prepara los datos y la configuración. Escribe en
//! `out`: `modelo.safetensors`, `epocas.jsonl`, `metricas.json` y un COG de
//! clases por cada imagen de prueba.
//!
//! Pensado para CI (Windows): entrenar es pesado para un portátil de 8 GB.

use std::error::Error;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use burn::tensor::Device;
use florast_core::{
    BlockSource, CancelToken, ComputePool, Engine, EngineOptions, MemoryBudget, MemoryLimit,
    RunOptions, SourceCtx, TileCache, Window,
};
use florast_io::{CogOptions, CogSource, StoreOptions};
use florast_ml::{
    ChipGrid, ChipRef, ChipSamples, ClassMetrics, Confusion, EpochReport, Labels, ModelInfo,
    ResUNetConfig, ResUNetModel, SegModel, SegNet, SegmentRequest, Segmenter, Split,
    TrainOptions, UNetConfig, UNetModel, prepare_segment, read_chip, train, train_bytes,
};
use florast_vector::Layer;
use serde::{Deserialize, Serialize};

type R<T> = Result<T, Box<dyn Error>>;

#[derive(Deserialize)]
struct Image {
    name: String,
    raster: PathBuf,
    labels: PathBuf,
    split: String,
}

#[derive(Deserialize)]
struct Config {
    images: Vec<Image>,
    out: PathBuf,
    chip: usize,
    stride: usize,
    epochs: usize,
    batch: usize,
    lr: f64,
    /// `"unet"` (usa `base` y `depth`) o `"resunet"` (usa `resnet`).
    #[serde(default = "unet")]
    arch: String,
    #[serde(default)]
    base: usize,
    #[serde(default)]
    depth: usize,
    #[serde(default)]
    resnet: Option<usize>,
    /// Pesos preentrenados del encoder (safetensors con prefijo `encoder.`).
    #[serde(default)]
    pretrained: Option<PathBuf>,
    #[serde(default)]
    cosine: bool,
    #[serde(default)]
    keep_best: bool,
    seed: u64,
    memory_mib: u64,
    /// Peso de la clase "copa" en la pérdida (fondo = 1).
    positive_weight: f32,
}

fn unet() -> String {
    "unet".into()
}

#[derive(Serialize)]
struct PerImage {
    name: String,
    split: String,
    unet: Vec<ClassMetrics>,
    exg: Vec<ClassMetrics>,
}

#[derive(Serialize)]
struct Summary {
    dataset: &'static str,
    train_images: Vec<String>,
    val_images: Vec<String>,
    test_images: Vec<String>,
    arch: String,
    pretrained: bool,
    params: usize,
    best_epoch: usize,
    train_bytes_bound: u64,
    budget_peak_mib: f64,
    rss_peak_mib: f64,
    train_seconds: f64,
    mean: Vec<f32>,
    std: Vec<f32>,
    exg_threshold: f32,
    test_unet: Vec<ClassMetrics>,
    test_unet_accuracy: Option<f64>,
    test_exg: Vec<ClassMetrics>,
    test_exg_accuracy: Option<f64>,
    per_image: Vec<PerImage>,
}

/// Muestrea el RSS del proceso cada 100 ms y guarda el máximo (en KiB).
struct RssPeak {
    peak: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl RssPeak {
    fn start() -> Self {
        let peak = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (p, st) = (Arc::clone(&peak), Arc::clone(&stop));
        let thread = std::thread::spawn(move || {
            while !st.load(Ordering::Relaxed) {
                let v = rss_mib();
                if v.is_finite() {
                    p.fetch_max((v * 1024.0) as u64, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        Self {
            peak,
            stop,
            thread: Some(thread),
        }
    }

    fn mib(&self) -> f64 {
        self.peak.load(Ordering::Relaxed) as f64 / 1024.0
    }

    fn finish(mut self) -> f64 {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        self.mib()
    }
}

/// Lo que devuelve el entrenamiento: parámetros, cota de memoria, época
/// elegida.
struct Fit {
    params: usize,
    bound: u64,
    epoch: usize,
}

#[allow(clippy::too_many_arguments)]
fn fit<N: SegNet>(
    mut model: SegModel<N>,
    cfg: &Config,
    pretrained: Option<&Path>,
    data: &ChipSamples,
    val: &ChipSamples,
    budget: &Arc<MemoryBudget>,
    info: &ModelInfo,
    out: &Path,
    rss: &RssPeak,
) -> R<Fit> {
    if let Some(p) = pretrained {
        model.load_weights(p, Some("encoder."))?;
        println!("encoder preentrenado cargado de {}", p.display());
    }
    let params = model.num_params();
    let bound = train_bytes(params as u64, model.scratch_bytes(cfg.chip), cfg.batch);
    let opts = TrainOptions {
        tile: cfg.chip,
        epochs: cfg.epochs,
        batch: cfg.batch,
        lr: cfg.lr,
        seed: cfg.seed,
        class_weights: Some(vec![1.0, cfg.positive_weight]),
        augment: true,
        cosine: cfg.cosine,
        keep_best: cfg.keep_best,
    };
    let mut log = File::create(out.join("epocas.jsonl"))?;
    let ckpt = out.join("modelo.safetensors");
    let t = train(
        model,
        data,
        Some(val),
        &opts,
        budget,
        &CancelToken::new(),
        |r: &EpochReport, m| {
            println!(
                "época {:>3}: pérdida {:.4}, IoU copa val {:?}, {:.1} s, RSS pico {:.0} MiB",
                r.epoch,
                r.train_loss,
                r.val.as_ref().and_then(|v| v.get(1)).and_then(|c| c.iou),
                r.seconds,
                rss.mib()
            );
            let line = serde_json::to_string(r)
                .map_err(|e| florast_core::FloRastError::internal(e.to_string()))?;
            writeln!(log, "{line}")
                .map_err(|e| florast_core::FloRastError::io("epocas.jsonl", e))?;
            m.to_inference()
                .save_safetensors(out.join("ultima.safetensors"), info)
        },
    )?;
    t.model.save_safetensors(&ckpt, info)?;
    Ok(Fit {
        params,
        bound,
        epoch: t.epoch,
    })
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

/// Lee todo un ráster chico (estas imágenes son de 400×400).
fn whole(src: &dyn BlockSource, rt: &tokio::runtime::Runtime) -> R<ndarray::Array3<f32>> {
    let s = src.spec();
    let budget = MemoryBudget::new(256 << 20);
    let cache = TileCache::new(&budget, 0);
    let compute = ComputePool::inline();
    let ctx = SourceCtx {
        cache: &cache,
        compute: &compute,
        budget: &budget,
    };
    let c = rt.block_on(read_chip(
        src,
        Window::new(0, 0, s.width, s.height),
        &ctx,
        &CancelToken::new(),
    ))?;
    Ok(c.image)
}

/// ExG = 2g − r − b con cromaticidades (r, g, b normalizados por su suma).
fn exg(img: &ndarray::Array3<f32>, r: usize, c: usize) -> Option<f32> {
    let (rr, gg, bb) = (img[[0, r, c]], img[[1, r, c]], img[[2, r, c]]);
    let s = rr + gg + bb;
    (s.is_finite() && s > 0.0).then(|| (2.0 * gg - rr - bb) / s)
}

/// Umbral de Otsu sobre valores en [-1, 2].
fn otsu(values: &[f32]) -> f32 {
    const N: usize = 300;
    let mut h = [0f64; N];
    let bin = |v: f32| (((v + 1.0) / 3.0 * N as f32) as usize).min(N - 1);
    values.iter().for_each(|&v| h[bin(v)] += 1.0);
    let total: f64 = h.iter().sum();
    let sum_all: f64 = h.iter().enumerate().map(|(i, &n)| i as f64 * n).sum();
    let (mut w0, mut s0, mut best, mut t) = (0.0, 0.0, -1.0, 0);
    for (i, &n) in h.iter().enumerate() {
        w0 += n;
        s0 += i as f64 * n;
        let w1 = total - w0;
        if w0 == 0.0 || w1 == 0.0 {
            continue;
        }
        let (m0, m1) = (s0 / w0, (sum_all - s0) / w1);
        let between = w0 * w1 * (m0 - m1) * (m0 - m1);
        if between > best {
            best = between;
            t = i;
        }
    }
    (t as f32 + 1.0) / N as f32 * 3.0 - 1.0
}

fn main() -> R<()> {
    let cfg_path = std::env::args()
        .nth(1)
        .ok_or("uso: train_segmenter <config.json>")?;
    let cfg: Config = serde_json::from_reader(File::open(&cfg_path)?)?;
    let base_dir = Path::new(&cfg_path).parent().unwrap_or(Path::new("."));
    let at = |p: &Path| {
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            base_dir.join(p)
        }
    };
    let out = at(&cfg.out);
    std::fs::create_dir_all(&out)?;
    let rt = tokio::runtime::Runtime::new()?;

    // 1. Fuentes y etiquetas.
    let mut sources: Vec<(Arc<dyn BlockSource>, Labels)> = Vec::new();
    let mut splits = Vec::new();
    for im in &cfg.images {
        let path = at(&im.raster);
        let src = rt.block_on(CogSource::open(
            path.to_str().ok_or("ruta no UTF-8")?,
            &StoreOptions::default(),
        ))?;
        let layer = Layer::read(at(&im.labels))?;
        let labels = Labels::new(&layer, src.spec(), None, None)?;
        let sp = match im.split.as_str() {
            "train" => Split::Train,
            "val" => Split::Val,
            "test" => Split::Test,
            o => return Err(format!("división desconocida '{o}'").into()),
        };
        splits.push(sp);
        sources.push((Arc::new(src), labels));
    }
    let names = |s: Split| -> Vec<String> {
        cfg.images
            .iter()
            .zip(&splits)
            .filter(|(_, x)| **x == s)
            .map(|(i, _)| i.name.clone())
            .collect()
    };

    // 2. Normalización con las imágenes de entrenamiento, y umbral ExG.
    let (mut sum, mut sq, mut n) = (vec![0f64; 3], vec![0f64; 3], 0f64);
    let mut exg_vals = Vec::new();
    let mut images = Vec::new();
    for ((src, _), sp) in sources.iter().zip(&splits) {
        let img = whole(src.as_ref(), &rt)?;
        if *sp == Split::Train {
            let (_, h, w) = img.dim();
            for r in 0..h {
                for c in 0..w {
                    if (0..3).any(|k| img[[k, r, c]].is_nan()) {
                        continue;
                    }
                    for k in 0..3 {
                        let v = f64::from(img[[k, r, c]]);
                        sum[k] += v;
                        sq[k] += v * v;
                    }
                    n += 1.0;
                    if (r + c) % 4 == 0 {
                        exg_vals.extend(exg(&img, r, c));
                    }
                }
            }
        }
        images.push(img);
    }
    let mean: Vec<f32> = sum.iter().map(|s| (s / n) as f32).collect();
    let std: Vec<f32> = (0..3)
        .map(|k| ((sq[k] / n - (sum[k] / n).powi(2)).max(1e-6)).sqrt() as f32)
        .collect();
    let thr = otsu(&exg_vals);
    println!("media {mean:?}, desviación {std:?}, umbral ExG {thr:.3}");

    // 3. Chips por imagen (la imagen entera va a una sola división).
    let mut items = [Vec::new(), Vec::new(), Vec::new()];
    for (si, ((src, _), sp)) in sources.iter().zip(&splits).enumerate() {
        let s = src.spec();
        let stride = if *sp == Split::Train {
            cfg.stride
        } else {
            cfg.chip
        };
        let g = ChipGrid::new(s.width, s.height, cfg.chip, stride)?;
        for (index, window) in g.windows().enumerate() {
            items[*sp as usize].push((
                si,
                ChipRef {
                    index,
                    window,
                    split: *sp,
                    labeled: true,
                },
            ));
        }
    }
    let budget = MemoryBudget::new(cfg.memory_mib << 20);
    let mk = |v: Vec<(usize, ChipRef)>| {
        ChipSamples::new(
            sources.clone(),
            v,
            mean.clone(),
            std.clone(),
            cfg.seed,
            rt.handle().clone(),
            Arc::clone(&budget),
        )
    };
    let [tr, va, te] = items;
    println!(
        "chips: entrenamiento {}, validación {}, prueba {}",
        tr.len(),
        va.len(),
        te.len()
    );
    let (train_s, val_s) = (mk(tr)?, mk(va)?);

    // 4. Entrenamiento.
    let info = ModelInfo {
        arch: cfg.arch.clone(),
        version: 1,
        in_channels: 3,
        classes: vec!["fondo".into(), "copa".into()],
        base: cfg.base,
        depth: cfg.depth,
        resnet: cfg.resnet,
        mean: mean.clone(),
        std: std.clone(),
        pixel_size: Some(0.1),
        tile: Some(cfg.chip),
        min_size: None,
        classic: None,
    };
    let pretrained = cfg.pretrained.as_ref().map(|p| at(p));
    let rss = RssPeak::start();
    let t0 = Instant::now();
    let dev = Device::flex().autodiff();
    let fitted = match (cfg.arch.as_str(), cfg.resnet) {
        ("resunet", Some(resnet)) => {
            let m = ResUNetModel::seeded(
                ResUNetConfig {
                    in_channels: 3,
                    classes: 2,
                    resnet,
                },
                dev,
                cfg.seed,
            )?;
            fit(m, &cfg, pretrained.as_deref(), &train_s, &val_s, &budget, &info, &out, &rss)?
        }
        ("unet", _) => {
            let m = UNetModel::seeded(
                UNetConfig {
                    in_channels: 3,
                    classes: 2,
                    base: cfg.base,
                    depth: cfg.depth,
                },
                dev,
                cfg.seed,
            )?;
            fit(m, &cfg, pretrained.as_deref(), &train_s, &val_s, &budget, &info, &out, &rss)?
        }
        (a, r) => return Err(format!("arquitectura '{a}' (resnet {r:?}) no soportada").into()),
    };
    let train_seconds = t0.elapsed().as_secs_f64();
    let ckpt = out.join("modelo.safetensors");
    println!(
        "modelo elegido: época {} de {} (pico de RSS hasta ahora {:.0} MiB)",
        fitted.epoch,
        cfg.epochs,
        rss.mib()
    );

    // 5. Prueba: U-Net y ExG por imagen.
    // Se evalúa la imagen entera (sin chips repetidos en los bordes).
    let mut unet_all = Confusion::new(2);
    let mut exg_all = Confusion::new(2);
    let mut per_image = Vec::new();
    let engine = Engine::new(EngineOptions {
        memory: MemoryLimit::Bytes(cfg.memory_mib << 20),
        ..Default::default()
    })?;
    for (si, im) in cfg.images.iter().enumerate() {
        if splits[si] != Split::Test {
            continue;
        }
        let (src, labels) = &sources[si];
        let s = src.spec();
        let truth = labels.mask(Window::new(0, 0, s.width, s.height));
        let img = &images[si];
        let mut c_exg = Confusion::new(2);
        let pred: Vec<u8> = (0..s.height * s.width)
            .map(|q| exg(img, q / s.width, q % s.width).map_or(255, |v| u8::from(v > thr)))
            .collect();
        c_exg.add(truth.iter().copied(), pred);
        exg_all.merge(&c_exg);
        // U-Net sobre la imagen entera, por teselas, a COG.
        let out_tif = out.join(format!("{}_unet.tif", im.name));
        let req = SegmentRequest {
            input: at(&im.raster).to_string_lossy().into_owned(),
            model: ckpt.clone(),
            output: out_tif.clone(),
            tile: Some(cfg.chip),
            overlap: Some(cfg.chip / 4),
            probabilities: false,
            cog: CogOptions::default(),
        };
        engine
            .spawn_prepared(
                Box::new(move |p| prepare_segment(&req, p)),
                RunOptions::default(),
            )?
            .wait()?;
        let o = rt.block_on(CogSource::open(
            out_tif.to_str().ok_or("ruta no UTF-8")?,
            &StoreOptions::default(),
        ))?;
        let seg = whole(&o, &rt)?;
        let mut c_unet = Confusion::new(2);
        c_unet.add(truth.iter().copied(), seg.iter().map(|v| *v as u8));
        unet_all.merge(&c_unet);
        per_image.push(PerImage {
            name: im.name.clone(),
            split: "test".into(),
            unet: (0..2).map(|k| c_unet.class(k)).collect(),
            exg: (0..2).map(|k| c_exg.class(k)).collect(),
        });
    }
    let rss_peak = rss.finish();
    let summary = Summary {
        dataset: "NeonTreeEvaluation, subconjunto con delineaciones manuales (Zenodo 15420565, CC-BY-4.0)",
        train_images: names(Split::Train),
        val_images: names(Split::Val),
        test_images: names(Split::Test),
        arch: match cfg.resnet {
            Some(r) if cfg.arch == "resunet" => format!("U-Net con encoder ResNet-{r}"),
            _ => format!("U-Net simple (base {}, profundidad {})", cfg.base, cfg.depth),
        },
        pretrained: pretrained.is_some(),
        params: fitted.params,
        best_epoch: fitted.epoch,
        train_bytes_bound: fitted.bound,
        budget_peak_mib: budget.peak() as f64 / (1u64 << 20) as f64,
        rss_peak_mib: rss_peak,
        train_seconds,
        mean,
        std,
        exg_threshold: thr,
        test_unet: (0..2).map(|k| unet_all.class(k)).collect(),
        test_unet_accuracy: unet_all.accuracy(),
        test_exg: (0..2).map(|k| exg_all.class(k)).collect(),
        test_exg_accuracy: exg_all.accuracy(),
        per_image,
    };
    serde_json::to_writer_pretty(File::create(out.join("metricas.json"))?, &summary)?;
    // Anotación visible sin iniciar sesión en GitHub.
    if std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
        println!(
            "::notice title=train_segmenter::IoU copa U-Net {:?} vs ExG {:?}; época {}; RSS pico {:.0} MiB; presupuesto pico {:.0} MiB; {:.0} s",
            summary.test_unet[1].iou,
            summary.test_exg[1].iou,
            summary.best_epoch,
            summary.rss_peak_mib,
            summary.budget_peak_mib,
            summary.train_seconds
        );
    }
    println!(
        "PRUEBA (bosques no vistos): IoU copa U-Net {:?} vs ExG {:?}; RSS pico {:.0} MiB",
        summary.test_unet[1].iou, summary.test_exg[1].iou, summary.rss_peak_mib
    );
    Ok(())
}
