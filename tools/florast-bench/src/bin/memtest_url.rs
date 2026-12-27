// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Prueba de memoria con COG remotos (HTTP/TLS incluidos en la medición).
//!
//! `memtest_url <rojo> <nir> <salida.tif> <presupuesto_MiB> <tesela_salida> [col fila ancho alto]`

use std::path::PathBuf;
use std::process::ExitCode;

use florast_bench::alloc::CountingAlloc;
use florast_bench::{NdviRun, ndvi_run};
use florast_core::{MemoryLimit, Window};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc::new();

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [red, nir, out, budget, tile, rest @ ..] = a.as_slice() else {
        return Err("uso: memtest_url <rojo> <nir> <salida.tif> <presupuesto_MiB> <tesela_salida> [col fila ancho alto]".into());
    };
    let window = match rest {
        [c, r, w, h] => Some(Window::new(c.parse()?, r.parse()?, w.parse()?, h.parse()?)),
        _ => None,
    };
    let r = ndvi_run(
        &NdviRun {
            red: red.clone(),
            nir: nir.clone(),
            out: PathBuf::from(out),
            memory: MemoryLimit::Bytes(budget.parse::<u64>()? * 1024 * 1024),
            threads: None,
            out_tile: tile.parse()?,
            cache_fraction: 0.25,
            window,
            compression: None,
            graph: false,
        },
        &|reset| ALLOC.sample(reset),
    )?;
    let mib = |b: u64| b as f64 / 1048576.0;
    println!("budget_mib={:.1}", mib(r.budget_limit));
    println!("budget_peak_mib={:.1}", mib(r.budget_peak));
    println!("heap_before_mib={:.1}", mib(r.heap_before));
    println!("heap_peak_mib={:.1}", mib(r.heap_peak));
    println!(
        "heap_over_budget_mib={:.1}",
        mib(r.heap_peak.saturating_sub(r.heap_before)) - mib(r.budget_limit)
    );
    if let Some(w) = window {
        let raw = (w.pixels() * (2 + 2 + 4)) as u64;
        println!("data_raw_mib={:.1}", mib(raw));
        println!(
            "data_over_budget_x={:.1}",
            raw as f64 / r.budget_limit as f64
        );
    }
    println!("bytes_read_mib={:.1}", mib(r.bytes_read));
    println!("requests={}", r.requests);
    println!(
        "cache_hits={} cache_misses={}",
        r.cache.hits, r.cache.misses
    );
    println!("blocks={} threads={}", r.blocks, r.threads);
    println!("elapsed_s={:.3}", r.elapsed.as_secs_f64());
    Ok(())
}
