// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Ejecuta una operación del grafo sobre una ventana de COG (locales o
//! remotos) para compararla con NumPy/GDAL (`tests/reference/compare_ops.py`).
//!
//! Uso:
//! `cargo run --release -p florast-ops --example ops_ref -- <op> <salida.tif> <col> <fila> <ancho> <alto> [--memory MiB] [--tile N] <entradas...>`
//!
//! Operaciones (entradas en la grilla de 10 m salvo las marcadas como 20 m,
//! que se amplían ×2; la ventana debe tener coordenadas pares):
//! - `ndvi nir rojo`, `ndwi verde nir`, `evi nir rojo azul`, `nbr nir swir2(20 m)`
//! - `reclass banda`: reflectancia < 0,05 → 1, < 0,15 → 2, resto → 3 (u8, nodata 0)
//! - `slope dem escala`, `aspect dem`, `mean|min|max radio dem`
//! - `composite (nir rojo scl(20 m))...`: NDVI sin nubes (SCL 3, 8, 9, 10 y
//!   0, 1) reducido en el tiempo; bandas: mediana, media, p25, mín, máx, conteo.

use std::sync::Arc;

use florast_core::{
    BlockSource, DType, Engine, EngineOptions, MemoryLimit, Raster, RunOptions, Upsample, Window,
    map_job,
};
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};
use florast_ops::focal::{Aspect, Moving, Slope, Stat};
use florast_ops::mask::{SCL_CLOUDS, SCL_INVALID, mask_scl};
use florast_ops::reclass::{Reclassify, Rule, reclassify};
use florast_ops::reduce::{Count, Max, Mean, Median, Min, Percentile};
use florast_ops::{index, output_spec};

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

struct Opener<'a> {
    engine: &'a Engine,
    store: StoreOptions,
    window: Window,
    stats: Vec<Arc<florast_io::IoStats>>,
    /// Grilla de salida: la de la primera fuente abierta (ya en 10 m).
    like: Option<florast_core::RasterSpec>,
}

impl Opener<'_> {
    /// Abre `url` en la ventana; `factor` 2 para bandas de 20 m.
    fn open(&mut self, url: &str, factor: usize) -> Res<Arc<dyn BlockSource>> {
        let src = self
            .engine
            .io_handle()
            .block_on(CogSource::open(url, &self.store))?;
        let w = self.window;
        if !w.col.is_multiple_of(factor)
            || !w.row.is_multiple_of(factor)
            || !w.width.is_multiple_of(factor)
            || !w.height.is_multiple_of(factor)
        {
            return Err(format!("la ventana {w:?} debe ser múltiplo de {factor}").into());
        }
        let src = src.with_window(Window::new(
            w.col / factor,
            w.row / factor,
            w.width / factor,
            w.height / factor,
        ))?;
        self.stats.push(Arc::clone(src.io_stats()));
        let src: Arc<dyn BlockSource> = Arc::new(src);
        let src: Arc<dyn BlockSource> = if factor == 1 {
            src
        } else {
            Arc::new(Upsample::new(src, factor)?)
        };
        self.like.get_or_insert_with(|| src.spec().clone());
        Ok(src)
    }

    fn band(&mut self, url: &str, factor: usize) -> Res<Raster> {
        Ok(Raster::source(self.open(url, factor)?, 0)?)
    }
}

fn run() -> Res<()> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut take = |flag: &str| -> Res<Option<usize>> {
        Ok(match args.iter().position(|a| a == flag) {
            Some(i) => {
                let v = args
                    .get(i + 1)
                    .ok_or(format!("falta el valor de {flag}"))?
                    .parse()?;
                args.drain(i..i + 2);
                Some(v)
            }
            None => None,
        })
    };
    let memory = take("--memory")?;
    let tile = take("--tile")?.unwrap_or(512);
    let [op, out, c, r, w, h, inputs @ ..] = args.as_slice() else {
        return Err("uso: ops_ref <op> <salida.tif> <col> <fila> <ancho> <alto> [--memory MiB] [--tile N] <entradas...>".into());
    };
    let window = Window::new(c.parse()?, r.parse()?, w.parse()?, h.parse()?);
    let engine = Engine::new(EngineOptions {
        memory: memory.map_or(MemoryLimit::Auto, |m| {
            MemoryLimit::Bytes(m as u64 * 1024 * 1024)
        }),
        ..Default::default()
    })?;
    let mut o = Opener {
        engine: &engine,
        store: StoreOptions::default(),
        window,
        stats: Vec::new(),
        like: None,
    };
    let arg = |i: usize| -> Res<&String> {
        inputs
            .get(i)
            .ok_or_else(|| format!("{op}: falta la entrada {i}").into())
    };

    let (outs, dtype, nodata): (Vec<Raster>, DType, Option<f64>) = match op.as_str() {
        "ndvi" => (
            vec![index::ndvi(&o.band(arg(0)?, 1)?, &o.band(arg(1)?, 1)?)],
            DType::F32,
            None,
        ),
        "ndwi" => (
            vec![index::ndwi(&o.band(arg(0)?, 1)?, &o.band(arg(1)?, 1)?)],
            DType::F32,
            None,
        ),
        "evi" => {
            let (n, r, b) = (
                o.band(arg(0)?, 1)?,
                o.band(arg(1)?, 1)?,
                o.band(arg(2)?, 1)?,
            );
            (vec![index::evi(&n, &r, &b)], DType::F32, None)
        }
        "nbr" => (
            vec![index::nbr(&o.band(arg(0)?, 1)?, &o.band(arg(1)?, 2)?)],
            DType::F32,
            None,
        ),
        "reclass" => {
            let t = Reclassify::new(
                vec![
                    Rule {
                        min: f64::NEG_INFINITY,
                        max: 0.05,
                        value: 1.0,
                    },
                    Rule {
                        min: 0.05,
                        max: 0.15,
                        value: 2.0,
                    },
                    Rule {
                        min: 0.15,
                        max: f64::INFINITY,
                        value: 3.0,
                    },
                ],
                None,
            )?;
            (
                vec![reclassify(&o.band(arg(0)?, 1)?, t)],
                DType::U8,
                Some(0.0),
            )
        }
        "slope" => {
            let scale: f64 = arg(1)?.parse()?;
            (
                vec![o.band(arg(0)?, 1)?.focal(Arc::new(Slope { scale }))],
                DType::F32,
                None,
            )
        }
        "aspect" => (
            vec![o.band(arg(0)?, 1)?.focal(Arc::new(Aspect))],
            DType::F32,
            None,
        ),
        "mean" | "min" | "max" => {
            let stat = match op.as_str() {
                "mean" => Stat::Mean,
                "min" => Stat::Min,
                _ => Stat::Max,
            };
            let radius: usize = arg(0)?.parse()?;
            (
                vec![o.band(arg(1)?, 1)?.focal(Arc::new(Moving { stat, radius }))],
                DType::F32,
                None,
            )
        }
        "composite" => {
            if inputs.is_empty() || inputs.len() % 3 != 0 {
                return Err("composite: entradas en tríos nir rojo scl".into());
            }
            let exclude: Vec<f64> = SCL_CLOUDS.iter().chain(&SCL_INVALID).copied().collect();
            let mut series = Vec::new();
            for t in inputs.chunks(3) {
                let nir = o.band(&t[0], 1)?;
                let red = o.band(&t[1], 1)?;
                let scl = o.band(&t[2], 2)?;
                series.push(mask_scl(&index::ndvi(&nir, &red), &scl, &exclude));
            }
            let outs = vec![
                Raster::reduce(&series, Arc::new(Median))?,
                Raster::reduce(&series, Arc::new(Mean))?,
                Raster::reduce(&series, Arc::new(Percentile::new(25.0)?))?,
                Raster::reduce(&series, Arc::new(Min))?,
                Raster::reduce(&series, Arc::new(Max))?,
                Raster::reduce(&series, Arc::new(Count))?,
            ];
            (outs, DType::F32, None)
        }
        other => return Err(format!("operación desconocida: {other}").into()),
    };

    let like = o.like.clone().ok_or("sin entradas")?;
    let spec = output_spec(&like, outs.len(), dtype, nodata);
    let sink = CogWriter::create(
        out,
        spec,
        CogOptions {
            tile_size: tile,
            ..Default::default()
        },
    )?;
    let (job, info) = map_job(&outs, Box::new(sink))?;
    println!("grafo: {info:?}");
    let res = engine.run(job, RunOptions::default())?;
    let read: u64 = o.stats.iter().map(|s| s.bytes()).sum();
    println!(
        "listo: {} ({} bloques, {:.2?}); leídos {:.1} MiB; pico reservado {:.1} MiB de {:.1} MiB; etapas {:?}",
        res.path.display(),
        res.blocks,
        res.elapsed,
        read as f64 / 1048576.0,
        engine.memory_budget().peak() as f64 / 1048576.0,
        engine.memory_budget().limit() as f64 / 1048576.0,
        res.stages
    );
    Ok(())
}
