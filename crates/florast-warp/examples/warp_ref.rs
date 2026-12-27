// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Reproyecta (y mosaiquea) COG a una grilla explícita, para compararlo con
//! `gdalwarp` sobre la misma grilla (`tests/reference/compare_warp.py`).
//!
//! `cargo run --release -p florast-warp --example warp_ref -- <near|bilinear|cubic> <salida.tif> <epsg> <res> <xmin> <ymax> <ancho> <alto> <entradas...>`
//!
//! Con varias entradas hace un mosaico: gana la primera con dato.

use std::sync::Arc;

use florast_core::{Affine, BlockSource, Crs, Engine, EngineOptions, MapFn, MapJob, RunOptions};
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};
use florast_warp::{Grid, Mosaic, Resampling, Warp};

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

fn run() -> Res<()> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [rs, out, epsg, res, xmin, ymax, w, h, inputs @ ..] = a.as_slice() else {
        return Err("uso: warp_ref <near|bilinear|cubic> <salida.tif> <epsg> <res> <xmin> <ymax> <ancho> <alto> <entradas...>".into());
    };
    let resampling = match rs.as_str() {
        "near" => Resampling::Nearest,
        "bilinear" => Resampling::Bilinear,
        "cubic" => Resampling::Cubic,
        o => return Err(format!("remuestreo desconocido: {o}").into()),
    };
    let res: f64 = res.parse()?;
    let grid = Grid {
        width: w.parse()?,
        height: h.parse()?,
        transform: Affine::north_up(xmin.parse()?, ymax.parse()?, res, res),
        crs: Crs::Epsg(epsg.parse()?),
    };
    let engine = Engine::new(EngineOptions::default())?;
    let store = StoreOptions::default();
    let mut parts: Vec<Arc<dyn BlockSource>> = Vec::new();
    let mut stats = Vec::new();
    for url in inputs {
        let src = engine.io_handle().block_on(CogSource::open(url, &store))?;
        stats.push(Arc::clone(src.io_stats()));
        let warp = Warp::new(Arc::new(src), &grid, resampling)?;
        println!("{url}: huella en la grilla {:?}", warp.footprint());
        parts.push(Arc::new(warp));
    }
    let src: Arc<dyn BlockSource> = if parts.len() == 1 {
        parts.remove(0)
    } else {
        Arc::new(Mosaic::new(parts)?)
    };
    let spec = src.spec().clone();
    let sink = CogWriter::create(out, spec, CogOptions::default())?;
    let copy: MapFn = Arc::new(|b, _| Ok(b[0].data.clone()));
    let job = MapJob::new(vec![src], copy, Box::new(sink))?.with_scratch_per_pixel(0);
    let r = engine.run(job, RunOptions::default())?;
    let read: u64 = stats.iter().map(|s| s.bytes()).sum();
    println!(
        "listo: {} ({} bloques, {:.2?}); leídos {:.1} MiB; pico reservado {:.1} MiB; etapas {:?}",
        r.path.display(),
        r.blocks,
        r.elapsed,
        read as f64 / 1048576.0,
        engine.memory_budget().peak() as f64 / 1048576.0,
        r.stages
    );
    Ok(())
}
