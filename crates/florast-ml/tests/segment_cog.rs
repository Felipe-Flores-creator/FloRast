// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Segmentación de punta a punta: COG de entrada → `prepare_segment` en el
//! motor con memoria limitada → COG de salida, comparado con la lectura
//! directa de la fuente de segmentación (deben ser idénticos).
//!
//! Usa el modelo de `FLORAST_ML_REF` (ver `torch_ref.rs`); sin la variable
//! no hace nada.
#![cfg(feature = "nn")]
#![allow(clippy::unwrap_used)]

/// Imprime y, en GitHub Actions, deja el texto como anotación pública.
fn report(msg: &str) {
    println!("{msg}");
    if std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
        println!("::notice title=florast-ml::{}", msg.replace('\n', " "));
    }
}

use std::sync::Arc;

use florast_core::{
    Affine, BlockData, BlockSource, CancelToken, ComputePool, Crs, DType, Engine, EngineOptions,
    Fetched, MapJob, MemoryBudget, MemoryLimit, RasterSpec, ReadCost, ReadPlan, Reservation,
    Result, RunOptions, SourceCtx, TileCache, Window,
};
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};
use florast_ml::{
    ModelInfo, NODATA_CLASS, SegmentOptions, SegmentOutput, SegmentRequest, Segmentation,
    UNetConfig, UNetModel, prepare_segment,
};
use futures::future::BoxFuture;
use ndarray::Array3;

struct Mem(RasterSpec);
struct Plan(Window);
struct Done(Window);
impl BlockSource for Mem {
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
            decoded: (self.0.pixels() * 12) as u64,
        }
    }
    fn start(self: Box<Self>, _: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        Box::pin(async move { Ok(Box::new(Done(self.0)) as Box<dyn Fetched>) })
    }
}
impl Fetched for Done {
    fn decode(self: Box<Self>, _: &CancelToken) -> Result<BlockData> {
        let w = self.0;
        Ok(BlockData::F32(Array3::from_shape_fn(
            (3, w.height, w.width),
            |(k, r, c)| {
                let (y, x) = (w.row + r, w.col + c);
                if y < 10 && x < 10 {
                    -9999.0
                } else {
                    ((x as f32 * 0.07 + k as f32).sin() + (y as f32 * 0.05).cos()) * 1.5
                }
            },
        )))
    }
}

#[test]
fn cog_to_cog_matches_direct_read() {
    let Ok(dir) = std::env::var("FLORAST_ML_REF") else {
        eprintln!("FLORAST_ML_REF no definida: se omite");
        return;
    };
    let dir = std::path::PathBuf::from(dir);
    let model_path = dir.join("unet.safetensors");
    let work = dir.join("cog");
    std::fs::create_dir_all(&work).unwrap();
    let (input, output) = (work.join("entrada.tif"), work.join("clases.tif"));

    let spec = RasterSpec::new(
        200,
        150,
        3,
        DType::F32,
        Affine::north_up(300_000.0, 6_200_000.0, 0.1, 0.1),
        Crs::Epsg(32719),
    )
    .unwrap()
    .with_nodata(Some(-9999.0));
    let engine = Engine::new(EngineOptions {
        memory: MemoryLimit::Bytes(256 << 20),
        ..Default::default()
    })
    .unwrap();
    let sink = CogWriter::create(&input, spec.clone(), CogOptions::default()).unwrap();
    engine
        .run(
            MapJob::copy(Arc::new(Mem(spec)), Box::new(sink)).unwrap(),
            RunOptions::default(),
        )
        .unwrap();

    let req = SegmentRequest {
        input: input.to_str().unwrap().into(),
        model: model_path.clone(),
        output: output.clone(),
        tile: Some(64),
        overlap: Some(16),
        probabilities: false,
        cog: CogOptions::default(),
    };
    let r = req.clone();
    let out = engine
        .spawn_prepared(
            Box::new(move |p| prepare_segment(&r, p)),
            RunOptions::default(),
        )
        .unwrap()
        .wait()
        .unwrap();
    report(&format!(
        "segmentación: {} bloques en {:?}; pico del presupuesto {:.1} MiB de 256 MiB",
        out.blocks,
        out.elapsed,
        engine.memory_budget().peak() as f64 / (1u64 << 20) as f64
    ));

    let rt = tokio::runtime::Runtime::new().unwrap();
    let (got, direct) = rt.block_on(async {
        let so = StoreOptions::default();
        let o = CogSource::open(output.to_str().unwrap(), &so)
            .await
            .unwrap();
        let s = o.spec().clone();
        assert_eq!(
            (s.width, s.height, s.bands, s.dtype),
            (200, 150, 1, DType::U8)
        );
        let got = o.read_window(Window::new(0, 0, 200, 150)).await.unwrap();

        let info = ModelInfo::read(&model_path).unwrap();
        let cfg = UNetConfig {
            in_channels: info.in_channels,
            classes: info.classes.len(),
            base: info.base,
            depth: info.depth,
        };
        let model = UNetModel::load_safetensors(cfg, &model_path).unwrap();
        let src = CogSource::open(input.to_str().unwrap(), &so).await.unwrap();
        let seg = Segmentation::new(
            Arc::new(src),
            Arc::new(model),
            SegmentOptions {
                tile: 64,
                overlap: 16,
                mean: info.mean,
                std: info.std,
                output: SegmentOutput::Classes,
            },
        )
        .unwrap();
        let budget = MemoryBudget::new(u64::MAX);
        let cache = TileCache::new(&budget, 0);
        let compute = ComputePool::inline();
        let ctx = SourceCtx {
            cache: &cache,
            compute: &compute,
            budget: &budget,
        };
        let p = seg.plan(Window::new(0, 0, 200, 150), &ctx).unwrap();
        let load = budget.try_reserve(p.cost().load).unwrap();
        let f = p.start(load).await.unwrap();
        (got, f.decode(&CancelToken::new()).unwrap())
    });
    let (BlockData::U8(g), BlockData::U8(d)) = (&got, &direct) else {
        unreachable!("se esperaban clases u8")
    };
    assert_eq!(g[[0, 0, 0]], NODATA_CLASS);
    assert_eq!(g, d, "el COG debe ser idéntico a la lectura directa");
    let mut hist = [0usize; 256];
    g.iter().for_each(|&v| hist[v as usize] += 1);
    report(&format!(
        "clases: {:?}",
        hist.iter()
            .enumerate()
            .filter(|(_, n)| **n > 0)
            .collect::<Vec<_>>()
    ));
}
