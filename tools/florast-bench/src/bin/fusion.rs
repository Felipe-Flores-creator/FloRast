// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Fusión: NDVI con la función de la Fase 1 (copia ambas bandas a `f64` del
//! tamaño del bloque) frente al grafo fusionado (Fase 3, fila por fila).
//!
//! `fusion <rojo> <nir> <salida.tif> <presupuesto_MiB> <tesela_salida> <reps> <hilos>`
//!
//! Mide tiempo total, tiempo de la etapa de mapeo, pico de memoria reservada
//! y pico de heap real (asignador instrumentado).

use std::path::PathBuf;
use std::process::ExitCode;

use florast_bench::alloc::CountingAlloc;
use florast_bench::{NdviRun, ndvi_run};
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

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [red, nir, out, budget, tile, reps, threads] = a.as_slice() else {
        return Err("uso: fusion <rojo> <nir> <salida.tif> <presupuesto_MiB> <tesela_salida> <reps> <hilos>".into());
    };
    let reps: usize = reps.parse()?;
    println!("modo\ttotal_s\tmapeo_s·hilo\tpico_reservado_MiB\tpico_heap_MiB");
    // Alterna los modos en cada repetición para repartir el ruido térmico.
    let mut res: [(Vec<f64>, Vec<f64>, u64, u64); 2] = Default::default();
    for _ in 0..reps {
        for (k, graph) in [false, true].into_iter().enumerate() {
            let r = ndvi_run(
                &NdviRun {
                    red: red.clone(),
                    nir: nir.clone(),
                    out: PathBuf::from(out),
                    memory: MemoryLimit::Bytes(budget.parse::<u64>()? << 20),
                    threads: Some(threads.parse()?),
                    out_tile: tile.parse()?,
                    cache_fraction: 0.25,
                    window: None,
                    compression: None,
                    graph,
                },
                &|reset| ALLOC.sample(reset),
            )?;
            res[k].0.push(r.elapsed.as_secs_f64());
            res[k].1.push(r.stages.map.as_secs_f64());
            res[k].2 = res[k].2.max(r.budget_peak);
            res[k].3 = res[k].3.max(r.heap_peak.saturating_sub(r.heap_before));
        }
    }
    for (k, name) in ["fase1_f64", "grafo_fusionado"].iter().enumerate() {
        let (t, m, bp, hp) = &res[k];
        println!(
            "{name}\t{:.2}\t{:.2}\t{:.1}\t{:.1}",
            median(t.clone()),
            median(m.clone()),
            *bp as f64 / 1048576.0,
            *hp as f64 / 1048576.0
        );
    }
    Ok(())
}
