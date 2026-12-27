// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Prueba 7 (memoria), versión de CI: NDVI sobre datos sintéticos ≥ 20× el
//! presupuesto; el heap real (asignador instrumentado) nunca supera el
//! presupuesto más el margen documentado en `docs/STABILITY.md`.
//!
//! Una sola prueba en este binario: el asignador cuenta todos los hilos.

#![allow(clippy::unwrap_used)]

use florast_bench::alloc::CountingAlloc;
use florast_bench::{NdviRun, ndvi_run, synth};
use florast_core::MemoryLimit;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc::new();

/// Margen sobre el presupuesto para memoria que el motor no controla
/// (runtime, metadatos, canales). Medido: 0 en todas las corridas de
/// `docs/STABILITY.md`; se deja 4 MiB de holgura.
const MARGIN: u64 = 4 << 20;

#[test]
fn heap_stays_within_budget_on_data_20x_larger() {
    let dir = std::env::temp_dir().join(format!("florast-memtest-{}", std::process::id()));
    let size = 3584;
    let (red, nir) = synth::ensure_inputs(&dir, size, 256).unwrap();
    let budget: u64 = 4 << 20;
    // 256: el criterio de 20×. 512: tesela de salida desalineada respecto del
    // origen y presupuesto mayor (un bloque de 512 no cabe en 4 MiB).
    for (out_tile, threads) in [(256, Some(1)), (256, Some(8)), (512, None)] {
        let out = dir.join("ndvi.tif");
        let r = ndvi_run(
            &NdviRun {
                red: red.to_string_lossy().into_owned(),
                nir: nir.to_string_lossy().into_owned(),
                out: out.clone(),
                memory: MemoryLimit::Bytes(if out_tile == 512 { 3 * budget } else { budget }),
                threads,
                out_tile,
                cache_fraction: 0.25,
                window: None,
                compression: None,
                graph: false,
            },
            &|reset| ALLOC.sample(reset),
        )
        .unwrap();
        let data = (size * size * (2 + 2 + 4)) as u64;
        let used = r.heap_peak.saturating_sub(r.heap_before);
        eprintln!(
            "tesela {out_tile}, hilos {}: datos {:.1}× el presupuesto; heap +{:.2} MiB, presupuesto {:.2} MiB (pico reservado {:.2} MiB)",
            r.threads,
            data as f64 / r.budget_limit as f64,
            used as f64 / 1048576.0,
            r.budget_limit as f64 / 1048576.0,
            r.budget_peak as f64 / 1048576.0,
        );
        if out_tile == 256 {
            assert!(data >= 20 * r.budget_limit, "datos < 20× el presupuesto");
        }
        assert!(
            used <= r.budget_limit + MARGIN,
            "heap +{used} > presupuesto {} + margen {MARGIN}",
            r.budget_limit
        );
        assert!(r.budget_peak <= r.budget_limit);
        let _ = std::fs::remove_file(out);
    }
    let _ = std::fs::remove_dir_all(dir);
}
