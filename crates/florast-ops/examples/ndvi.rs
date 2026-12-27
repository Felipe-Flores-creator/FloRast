// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! NDVI de punta a punta: COG (local o remoto) → NDVI por bloques → COG atómico.
//!
//! Uso:
//! `cargo run --release -p florast-ops --example ndvi -- <rojo> <nir> <salida.tif> [col fila ancho alto] [--tile N]`

use std::sync::Arc;
use std::time::Duration;

use florast_core::{BlockSource, Engine, EngineOptions, MapJob, RunOptions, Window};
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};
use florast_ops::{NdviParams, ndvi, ndvi_output_spec};

fn main() -> std::process::ExitCode {
    match run() {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut tile = 512usize;
    if let Some(i) = args.iter().position(|a| a == "--tile") {
        tile = args.get(i + 1).ok_or("falta el valor de --tile")?.parse()?;
        args.drain(i..i + 2);
    }
    let (red_url, nir_url, out) = match args.as_slice() {
        [r, n, o, ..] => (r.clone(), n.clone(), o.clone()),
        _ => {
            return Err(
                "uso: ndvi <rojo> <nir> <salida.tif> [col fila ancho alto] [--tile N]".into(),
            );
        }
    };
    let window = match args.get(3..7) {
        Some([c, r, w, h]) => Some(Window::new(c.parse()?, r.parse()?, w.parse()?, h.parse()?)),
        _ => None,
    };

    let engine = Engine::new(EngineOptions::default())?;
    println!(
        "hilos de cómputo: {}; límite de memoria: {:.0} MiB",
        engine.compute_threads(),
        engine.memory_budget().limit() as f64 / 1048576.0
    );
    let store = StoreOptions::default();
    let (mut red, mut nir) = engine.io_handle().block_on(async {
        futures::try_join!(
            CogSource::open(&red_url, &store),
            CogSource::open(&nir_url, &store)
        )
    })?;
    if let Some(w) = window {
        red = red.with_window(w)?;
        nir = nir.with_window(w)?;
    }
    let params = NdviParams::from_specs(red.spec(), nir.spec());
    println!("parámetros: {params:?}");
    let spec = ndvi_output_spec(red.spec());
    println!(
        "salida: {}×{} px, teselas de {tile}",
        spec.width, spec.height
    );
    let sink = CogWriter::create(
        &out,
        spec,
        CogOptions {
            tile_size: tile,
            ..Default::default()
        },
    )?;
    let (rs, ns) = (Arc::clone(red.io_stats()), Arc::clone(nir.io_stats()));
    let job = MapJob::new(
        vec![Arc::new(red), Arc::new(nir)],
        ndvi(params),
        Box::new(sink),
    )?;
    let handle = engine.spawn(job, RunOptions::default())?;
    loop {
        if let Some(r) = handle.wait_timeout(Duration::from_secs(2)) {
            let o = r?;
            println!(
                "listo: {} ({} bloques, {:.2?}); leídos {:.1} MiB; pico de memoria reservada {:.1} MiB",
                o.path.display(),
                o.blocks,
                o.elapsed,
                (rs.bytes() + ns.bytes()) as f64 / 1048576.0,
                engine.memory_budget().peak() as f64 / 1048576.0
            );
            return Ok(());
        }
        let p = handle.progress();
        println!(
            "{:>5.1}% {}/{} bloques, ETA {:?}",
            p.fraction * 100.0,
            p.blocks_done,
            p.blocks_total,
            p.eta.map(|d| d.as_secs())
        );
    }
}
