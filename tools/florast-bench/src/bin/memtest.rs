// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Prueba de memoria (prueba 7 de `prompt_florast.md`): NDVI sobre datos
//! sintéticos mucho mayores que el presupuesto, midiendo el heap real con un
//! asignador instrumentado.
//!
//! `memtest <dir> <tamaño> <tesela_origen> <tesela_salida> <presupuesto_MiB|auto> [hilos]`
//!
//! Imprime una línea `clave=valor` por métrica. Código de salida 0 si terminó.
//!
//! Con `FLORAST_MEMTEST_WAIT=1` genera los datos y espera una línea en la
//! entrada estándar antes de medir (para que un proceso padre lo meta en un
//! Job Object o cgroup antes de la corrida).

use std::path::PathBuf;
use std::process::ExitCode;

use florast_bench::alloc::CountingAlloc;
use florast_bench::{NdviRun, file_len, ndvi_run, synth};
use florast_core::MemoryLimit;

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
    let [dir, size, src_tile, out_tile, budget, rest @ ..] = a.as_slice() else {
        return Err("uso: memtest <dir> <tamaño> <tesela_origen> <tesela_salida> <presupuesto_MiB|auto> [hilos]".into());
    };
    let dir = PathBuf::from(dir);
    let (size, src_tile, out_tile): (usize, usize, usize) =
        (size.parse()?, src_tile.parse()?, out_tile.parse()?);
    let memory = if budget == "auto" {
        MemoryLimit::Auto
    } else {
        MemoryLimit::Bytes(budget.parse::<u64>()? * 1024 * 1024)
    };
    let threads = rest.first().map(|t| t.parse()).transpose()?;
    let (red, nir) = synth::ensure_inputs(&dir, size, src_tile)?;
    if std::env::var_os("FLORAST_MEMTEST_WAIT").is_some() {
        println!("listo_para_medir");
        let mut line = String::new();
        std::io::stdin().read_line(&mut line)?;
    }
    let out = dir.join(format!("ndvi_{size}_{out_tile}.tif"));
    let r = ndvi_run(
        &NdviRun {
            red: red.to_string_lossy().into_owned(),
            nir: nir.to_string_lossy().into_owned(),
            out: out.clone(),
            memory,
            threads,
            out_tile,
            cache_fraction: 0.25,
            window: None,
            compression: None,
            graph: false,
        },
        &|reset| ALLOC.sample(reset),
    )?;
    let mib = |b: u64| b as f64 / 1048576.0;
    let input_raw = 2 * (size * size * 2) as u64;
    let output_raw = (size * size * 4) as u64;
    println!("budget_mib={:.1}", mib(r.budget_limit));
    println!("budget_peak_mib={:.1}", mib(r.budget_peak));
    println!("heap_before_mib={:.1}", mib(r.heap_before));
    println!("heap_peak_mib={:.1}", mib(r.heap_peak));
    println!(
        "heap_over_budget_mib={:.1}",
        mib(r.heap_peak.saturating_sub(r.heap_before)) - mib(r.budget_limit)
    );
    println!("input_raw_mib={:.1}", mib(input_raw));
    println!("output_raw_mib={:.1}", mib(output_raw));
    println!(
        "data_over_budget_x={:.1}",
        (input_raw + output_raw) as f64 / r.budget_limit as f64
    );
    println!(
        "input_files_mib={:.1}",
        mib(file_len(&red) + file_len(&nir))
    );
    println!("bytes_read_mib={:.1}", mib(r.bytes_read));
    println!("requests={}", r.requests);
    println!(
        "cache_hits={} cache_misses={}",
        r.cache.hits, r.cache.misses
    );
    println!("blocks={} threads={}", r.blocks, r.threads);
    println!("elapsed_s={:.3}", r.elapsed.as_secs_f64());
    let _ = std::fs::remove_file(out);
    Ok(())
}
