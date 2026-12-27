// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Curva de speedup: NDVI con 1..N hilos de cómputo (mediana de `reps` corridas).
//!
//! `speedup <rojo> <nir> <salida.tif> <presupuesto_MiB> <tesela_salida> <reps> <hilos,hilos,...> [deflate|none]`

use std::path::PathBuf;
use std::process::ExitCode;

use florast_bench::{NdviRun, ndvi_run};
use florast_core::MemoryLimit;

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
    let [red, nir, out, budget, tile, reps, threads, rest @ ..] = a.as_slice() else {
        return Err("uso: speedup <rojo> <nir> <salida.tif> <presupuesto_MiB> <tesela_salida> <reps> <hilos,...>".into());
    };
    let reps: usize = reps.parse()?;
    let compression = match rest.first().map(String::as_str) {
        Some("none") => Some(florast_io::Compression::None),
        _ => None,
    };
    let threads: Vec<usize> = threads
        .split(',')
        .map(|t| t.parse())
        .collect::<Result<_, _>>()?;
    println!(
        "hilos\tmediana_s\tmin_s\tmax_s\tspeedup\teficiencia\tMiB_leidos\tpico_reservado_MiB\t[etapas, s·hilo: lectura decodif mapeo codif escritura espera_mem]"
    );
    let mut base = None;
    for t in threads {
        let mut times = Vec::with_capacity(reps);
        let mut last = None;
        for _ in 0..reps {
            let r = ndvi_run(
                &NdviRun {
                    red: red.clone(),
                    nir: nir.clone(),
                    out: PathBuf::from(out),
                    memory: MemoryLimit::Bytes(budget.parse::<u64>()? << 20),
                    threads: Some(t),
                    out_tile: tile.parse()?,
                    cache_fraction: 0.25,
                    window: None,
                    compression,
                    graph: false,
                },
                &|_| (0, 0),
            )?;
            times.push(r.elapsed.as_secs_f64());
            last = Some(r);
        }
        times.sort_by(f64::total_cmp);
        let med = times[times.len() / 2];
        let b = *base.get_or_insert(med);
        let r = last.ok_or("sin corridas")?;
        let st = r.stages;
        println!(
            "{t}\t{med:.3}\t{:.3}\t{:.3}\t{:.2}\t{:.2}\t{:.1}\t{:.1}\t[{:.1} {:.1} {:.1} {:.1} {:.1} {:.1}]",
            times[0],
            times[times.len() - 1],
            b / med,
            b / med / t as f64,
            r.bytes_read as f64 / 1048576.0,
            r.budget_peak as f64 / 1048576.0,
            st.read.as_secs_f64(),
            st.decode.as_secs_f64(),
            st.map.as_secs_f64(),
            st.encode.as_secs_f64(),
            st.write.as_secs_f64(),
            st.memory_wait.as_secs_f64(),
        );
    }
    let _ = std::fs::remove_file(out);
    Ok(())
}
