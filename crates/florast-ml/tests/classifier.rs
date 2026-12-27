// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Modelos clásicos de punta a punta, con archivos: COG y GeoJSON →
//! `fit_classifier` → `.safetensors` → `prepare_segment` → COG.
#![cfg(feature = "classic")]
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use florast_core::{
    Affine, BlockData, BlockSource, CancelToken, Crs, DType, Engine, EngineOptions, Fetched,
    FloRastError, MapJob, MemoryLimit, RasterSpec, ReadCost, ReadPlan, Reservation, Result,
    RunOptions, SourceCtx, Window,
};
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};
use florast_ml::{
    ClassicModel, ClassifierOptions, ClassifierReport, Confusion, Feature, FitImage, FitResources,
    ForestOptions, ModelInfo, NODATA_CLASS, SegmentRequest, Split, SvmOptions, Unlabeled,
    fit_classifier, prepare_segment,
};
use futures::future::BoxFuture;
use ndarray::Array3;

const W: usize = 300;
const H: usize = 200;

/// Clase real de un píxel: franjas onduladas de tres clases.
fn truth(row: usize, col: usize) -> u8 {
    let wave = (row as f32 * 0.05).sin() * 12.0;
    (((col as f32 + wave + 20.0) / 40.0) as usize % 3) as u8
}

/// Ráster `u16` de 3 bandas. Dos clases solo se distinguen por el cociente
/// de dos bandas; el brillo cambia de lugar en lugar. Las 5 primeras filas no
/// tienen dato (0), y un píxel suelto tiene 0 en una sola banda.
struct Scene(RasterSpec);
struct Plan(Window);
struct Done(Window);

fn value(band: usize, row: usize, col: usize) -> u16 {
    if row < 5 || (band == 0 && (row, col) == (50, 50)) {
        return 0;
    }
    let noise = ((row * 7919 + col * 104_729 + band * 31) % 97) as f32 / 97.0;
    let light = 1000.0 + 800.0 * ((row / 9 + col / 7) % 5) as f32;
    let k = [[1.0, 1.0, 0.6], [1.0, 1.6, 0.6], [1.0, 1.3, 1.5]][truth(row, col) as usize][band];
    (light * k * (0.95 + 0.1 * noise)) as u16
}

impl BlockSource for Scene {
    fn spec(&self) -> &RasterSpec {
        &self.0
    }
    fn plan(&self, w: Window, _: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(Plan(w)))
    }
}
impl ReadPlan for Plan {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: 0,
            decoded: (self.0.pixels() * 6) as u64,
        }
    }
    fn start(self: Box<Self>, _: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        Box::pin(async move { Ok(Box::new(Done(self.0)) as Box<dyn Fetched>) })
    }
}
impl Fetched for Done {
    fn decode(self: Box<Self>, _: &CancelToken) -> Result<BlockData> {
        let w = self.0;
        Ok(BlockData::U16(Array3::from_shape_fn(
            (3, w.height, w.width),
            |(b, r, c)| value(b, w.row + r, w.col + c),
        )))
    }
}

/// Carpeta temporal que se borra al terminar.
struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("florast-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        Self(d)
    }
    fn at(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn engine(threads: usize) -> Engine {
    Engine::new(EngineOptions {
        memory: MemoryLimit::Bytes(256 << 20),
        compute_threads: Some(threads),
        ..Default::default()
    })
    .unwrap()
}

fn write_scene(e: &Engine, path: &Path) {
    let t = Affine::north_up(300_000.0, 6_000_000.0, 10.0, 10.0);
    let spec = RasterSpec::new(W, H, 3, DType::U16, t, Crs::Epsg(32719))
        .unwrap()
        .with_nodata(Some(0.0));
    let sink = CogWriter::create(path, spec.clone(), CogOptions::default()).unwrap();
    let job = MapJob::copy(Arc::new(Scene(spec)), Box::new(sink)).unwrap();
    e.run(job, RunOptions::default()).unwrap();
}

/// Muestras sueltas: cuadrados de 6×6 px con la clase de su centro.
fn write_labels(path: &Path) {
    let mut f = Vec::new();
    for row in (8..H - 6).step_by(14) {
        for col in (4..W - 6).step_by(14) {
            let k = truth(row + 3, col + 3);
            let pure = (0..36).all(|i| truth(row + i / 6, col + i % 6) == k);
            if !pure {
                continue;
            }
            let (x0, x1) = (300_000 + col * 10, 300_000 + (col + 6) * 10);
            let (y0, y1) = (6_000_000 - row * 10, 6_000_000 - (row + 6) * 10);
            let name = ["agua", "bosque", "suelo"][k as usize];
            f.push(format!(
                r#"{{"type":"Feature","properties":{{"clase":"{name}"}},"geometry":{{"type":"Polygon",
                "coordinates":[[[{x0},{y0}],[{x1},{y0}],[{x1},{y1}],[{x0},{y1}],[{x0},{y0}]]]}}}}"#
            ));
        }
    }
    let text = format!(
        r#"{{"type":"FeatureCollection","crs":{{"type":"name","properties":{{"name":"EPSG:32719"}}}},
        "features":[{}]}}"#,
        f.join(",")
    );
    std::fs::write(path, text).unwrap();
}

fn options() -> ClassifierOptions {
    ClassifierOptions {
        model: ClassicModel::Forest(ForestOptions {
            trees: 25,
            max_depth: None,
            min_leaf: 1,
            class_weights: None,
            seed: 3,
        }),
        seed: 3,
        class_property: Some("clase".into()),
        unlabeled: Unlabeled::Ignore,
        extra: vec![Feature::Index { a: 1, b: 0 }, Feature::Index { a: 2, b: 0 }],
        radii: vec![2],
        samples_per_class: 600,
        block: None,
        val_fraction: 0.0,
        test_fraction: 0.3,
    }
}

fn fit(e: &Engine, d: &Dir, model: &str, o: &ClassifierOptions) -> Result<ClassifierReport> {
    let images = [FitImage {
        raster: d.at("escena.tif").to_str().unwrap().into(),
        labels: d.at("clases.geojson"),
        split: None,
    }];
    let r = FitResources {
        io: e.io_handle(),
        compute: e.compute(),
        threads: e.compute_threads(),
        budget: e.memory_budget(),
        cancel: &CancelToken::new(),
    };
    fit_classifier(&images, &d.at(model), o, &r, &|_, _, _| {})
}

fn segment(e: &Engine, d: &Dir, model: &str, out: &str, probabilities: bool) -> Result<BlockData> {
    let req = SegmentRequest {
        input: d.at("escena.tif").to_str().unwrap().into(),
        model: d.at(model),
        output: d.at(out),
        tile: None,
        overlap: None,
        probabilities,
        cog: CogOptions {
            tile_size: if probabilities { 128 } else { 64 },
            ..Default::default()
        },
    };
    run(e, req)?;
    let path = d.at(out);
    let read = async {
        let s = CogSource::open(path.to_str().unwrap(), &StoreOptions::default()).await?;
        s.read_window(Window::new(0, 0, W, H)).await
    };
    e.io_handle().block_on(read)
}

fn run(e: &Engine, req: SegmentRequest) -> Result<()> {
    e.spawn_prepared(
        Box::new(move |p| prepare_segment(&req, p)),
        RunOptions::default(),
    )?
    .wait()
    .map(|_| ())
}

#[test]
fn files_to_model_to_map() {
    let d = Dir::new("clasico");
    let e = engine(3);
    write_scene(&e, &d.at("escena.tif"));
    write_labels(&d.at("clases.geojson"));
    let r = fit(&e, &d, "m.safetensors", &options()).unwrap();
    assert_eq!(r.info.classes, ["agua", "bosque", "suelo"]);
    assert!(r.samples.iter().all(|n| (100..=600).contains(n)), "{r:?}");
    assert_eq!((r.val.is_none(), r.warnings.len()), (true, 0), "{r:?}");
    assert_eq!(r.importance.len(), 3 + 2 + 6);
    let test = r.test.as_ref().unwrap();
    assert!(test.iter().all(|m| m.iou.unwrap() > 0.95), "{test:?}");
    assert_eq!(ModelInfo::read(d.at("m.safetensors")).unwrap(), r.info);

    // El mapa entero, también donde no había etiquetas.
    let BlockData::U8(map) = segment(&e, &d, "m.safetensors", "mapa.tif", false).unwrap() else {
        unreachable!("se esperaban clases u8")
    };
    let mut all = Confusion::new(3);
    for ((_, row, col), k) in map.indexed_iter() {
        if row < 5 {
            assert_eq!(*k, NODATA_CLASS);
        } else {
            // Un 0 en una sola banda de enteros sin signo es un valor.
            assert_ne!(*k, NODATA_CLASS, "({row}, {col})");
            all.add([truth(row, col)], [*k]);
        }
    }
    assert!(all.accuracy().unwrap() > 0.95, "{:?}", all.accuracy());

    // Probabilidades: suman 1, y la mayor es la clase del mapa.
    let BlockData::F32(p) = segment(&e, &d, "m.safetensors", "prob.tif", true).unwrap() else {
        unreachable!("se esperaban probabilidades f32")
    };
    assert_eq!(p.dim(), (3, H, W));
    for ((_, row, col), k) in map.indexed_iter() {
        let v = [0, 1, 2].map(|k| p[[k, row, col]]);
        if *k == NODATA_CLASS {
            assert!(v.iter().all(|x| x.is_nan()));
        } else {
            assert!((v.iter().sum::<f32>() - 1.0).abs() < 1e-5);
            assert!(v.iter().all(|x| *x <= v[*k as usize]));
        }
    }
    // Fuera de la caché de teselas, no queda nada reservado.
    e.tile_cache().clear();
    assert_eq!(e.memory_budget().used(), 0);
}

#[test]
fn same_file_for_any_number_of_threads() {
    let d = Dir::new("clasico-hilos");
    let e = engine(1);
    write_scene(&e, &d.at("escena.tif"));
    write_labels(&d.at("clases.geojson"));
    let one = fit(&e, &d, "a.safetensors", &options()).unwrap();
    let four = fit(&engine(4), &d, "b.safetensors", &options()).unwrap();
    assert_eq!(one.test, four.test);
    assert_eq!(
        std::fs::read(d.at("a.safetensors")).unwrap(),
        std::fs::read(d.at("b.safetensors")).unwrap()
    );
}

#[test]
fn misuse_and_broken_files_fail_clearly() {
    let d = Dir::new("clasico-errores");
    let e = engine(2);
    write_scene(&e, &d.at("escena.tif"));
    write_labels(&d.at("clases.geojson"));
    let text = |r: Result<()>| match r {
        Err(FloRastError::InvalidInput(m)) => m,
        other => unreachable!("se esperaba un error de uso: {other:?}"),
    };
    // Una sola clase sin fondo.
    let o = ClassifierOptions {
        class_property: None,
        ..options()
    };
    let m = text(fit(&e, &d, "m.safetensors", &o).map(|_| ()));
    assert!(m.contains("dos clases"), "{m}");
    // Todo a prueba: no queda con qué entrenar, y dice qué clase falta.
    let o = ClassifierOptions {
        test_fraction: 1.0,
        ..options()
    };
    let m = text(fit(&e, &d, "m.safetensors", &o).map(|_| ()));
    assert!(m.contains("bosque") && m.contains("block"), "{m}");
    assert!(!d.at("m.safetensors").exists());

    // La imagen entera, con fondo, y la división a mano.
    fit(&e, &d, "m.safetensors", &options()).unwrap();
    let req = SegmentRequest {
        input: d.at("escena.tif").to_str().unwrap().into(),
        model: d.at("m.safetensors"),
        output: d.at("x.tif"),
        tile: Some(64),
        overlap: None,
        probabilities: false,
        cog: CogOptions::default(),
    };
    assert!(text(run(&e, req.clone())).contains("tile"));
    // Un archivo cortado, y uno con un nodo que apunta hacia atrás.
    let good = std::fs::read(d.at("m.safetensors")).unwrap();
    std::fs::write(d.at("m.safetensors"), &good[..good.len() - 100]).unwrap();
    let req = SegmentRequest { tile: None, ..req };
    text(run(&e, req.clone()));
    let info = ModelInfo::read({
        std::fs::write(d.at("m.safetensors"), &good).unwrap();
        d.at("m.safetensors")
    })
    .unwrap();
    assert!(florast_ml::load_forest(&info, &d.at("m.safetensors")).is_ok());
    let (n, mut bad) = (u64::from_le_bytes(good[..8].try_into().unwrap()), good);
    let head: serde_json::Value = serde_json::from_slice(&bad[8..8 + n as usize]).unwrap();
    let at = head["left"]["data_offsets"][0].as_u64().unwrap() + 8 + n;
    bad[at as usize..at as usize + 4].fill(0);
    std::fs::write(d.at("m.safetensors"), &bad).unwrap();
    assert!(text(run(&e, req)).contains("nodo 0"));
    assert!(!d.at("x.tif").exists());
}

#[test]
fn whole_images_and_background() {
    let d = Dir::new("clasico-fondo");
    let e = engine(2);
    write_scene(&e, &d.at("escena.tif"));
    write_labels(&d.at("clases.geojson"));
    let image = |split| FitImage {
        raster: d.at("escena.tif").to_str().unwrap().into(),
        labels: d.at("clases.geojson"),
        split: Some(split),
    };
    let r = FitResources {
        io: e.io_handle(),
        compute: e.compute(),
        threads: 2,
        budget: e.memory_budget(),
        cancel: &CancelToken::new(),
    };
    let o = ClassifierOptions {
        unlabeled: Unlabeled::Background,
        radii: vec![],
        ..options()
    };
    let images = [image(Split::Train), image(Split::Val)];
    let r = fit_classifier(&images, &d.at("m.safetensors"), &o, &r, &|_, _, _| {}).unwrap();
    assert_eq!(r.info.classes, ["fondo", "agua", "bosque", "suelo"]);
    assert_eq!((r.block, r.test.is_none()), (None, true));
    // Se mide la imagen entera menos las 5 filas sin dato.
    let val: u64 = r.val.unwrap().iter().map(|m| m.support).sum();
    assert_eq!(val, (W * (H - 5)) as u64);
}

#[test]
fn svm_files_to_model_to_map() {
    let d = Dir::new("clasico-svm");
    let e = engine(3);
    write_scene(&e, &d.at("escena.tif"));
    write_labels(&d.at("clases.geojson"));
    for rbf in [true, false] {
        let mut o = ClassifierOptions {
            model: ClassicModel::Svm(SvmOptions {
                rbf,
                c: 1.0,
                gamma: None,
                tolerance: 1e-3,
                class_weights: None,
            }),
            samples_per_class: 150,
            radii: vec![],
            val_fraction: 0.2,
            ..options()
        };
        let r = fit(&e, &d, "m.safetensors", &o).unwrap();
        assert_eq!((r.info.arch.as_str(), r.importance.len()), ("svm", 0));
        assert_eq!(r.warnings, Vec::<String>::new());
        assert!(r.val.is_some());
        let test = r.test.unwrap();
        assert!(test.iter().all(|m| m.iou.unwrap() > 0.9), "{rbf} {test:?}");
        let BlockData::U8(map) = segment(&e, &d, "m.safetensors", "mapa.tif", false).unwrap()
        else {
            unreachable!("se esperaban clases u8")
        };
        let mut all = Confusion::new(3);
        for ((_, row, col), k) in map.indexed_iter().filter(|(_, k)| **k != NODATA_CLASS) {
            all.add([truth(row, col)], [*k]);
        }
        assert_eq!(all.total(), (W * (H - 5)) as u64);
        assert!(all.accuracy().unwrap() > 0.95, "{rbf} {:?}", all.accuracy());
        let BlockData::F32(p) = segment(&e, &d, "m.safetensors", "prob.tif", true).unwrap() else {
            unreachable!("se esperaban probabilidades f32")
        };
        for ((_, row, col), k) in map.indexed_iter().filter(|(_, k)| **k != NODATA_CLASS) {
            let v = [0, 1, 2].map(|k| p[[k, row, col]]);
            assert!((v.iter().sum::<f32>() - 1.0).abs() < 1e-5);
            assert!(v.iter().all(|x| *x <= v[*k as usize]));
        }

        // Sin validación hay clases, pero no probabilidades, y lo dice.
        o.val_fraction = 0.0;
        let r = fit(&e, &d, "sin.safetensors", &o).unwrap();
        assert!(r.warnings.iter().any(|w| w.contains("probabilidades")));
        segment(&e, &d, "sin.safetensors", "mapa2.tif", false).unwrap();
        let err = segment(&e, &d, "sin.safetensors", "prob2.tif", true).unwrap_err();
        assert!(err.to_string().contains("val_fraction"), "{err}");
    }
    e.tile_cache().clear();
    assert_eq!(e.memory_budget().used(), 0);
}
