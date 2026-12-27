// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Herramientas de medición de FloRast (no se publican).
//!
//! - [`alloc::CountingAlloc`]: asignador global que cuenta bytes vivos y pico.
//! - [`synth`]: datos sintéticos (COG rojo/NIR) para las pruebas de memoria y
//!   rendimiento, generados con el propio motor.
//! - [`ndvi_run`]: corrida de NDVI instrumentada.

pub mod alloc;
pub mod synth;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use florast_core::{
    BlockSource, CacheStats, Engine, EngineOptions, MapJob, MemoryLimit, Raster, Result,
    RunOptions, map_job,
};
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};
use florast_ops::{NdviParams, ndvi, ndvi_output_spec};

/// Parámetros de una corrida de NDVI.
#[derive(Debug, Clone)]
pub struct NdviRun {
    /// COG de la banda roja.
    pub red: String,
    /// COG de la banda NIR.
    pub nir: String,
    /// Salida.
    pub out: std::path::PathBuf,
    /// Límite de memoria del motor.
    pub memory: MemoryLimit,
    /// Hilos de cómputo (`None` = por defecto).
    pub threads: Option<usize>,
    /// Tesela de salida.
    pub out_tile: usize,
    /// Fracción de caché.
    pub cache_fraction: f64,
    /// Subventana de las entradas (`None` = completas).
    pub window: Option<florast_core::Window>,
    /// Compresión de la salida (`None` = la de `CogOptions::default`).
    pub compression: Option<florast_io::Compression>,
    /// `true`: NDVI con el grafo fusionado (Fase 3); `false`: la función de
    /// mapeo de la Fase 1 (copia cada banda a `f64`).
    pub graph: bool,
}

/// Resultado de una corrida.
#[derive(Debug, Clone)]
pub struct NdviReport {
    /// Límite del presupuesto (bytes).
    pub budget_limit: u64,
    /// Pico reservado en el presupuesto (bytes).
    pub budget_peak: u64,
    /// Heap vivo antes de lanzar el trabajo (bytes; 0 sin asignador instrumentado).
    pub heap_before: u64,
    /// Pico de heap durante el trabajo (bytes).
    pub heap_peak: u64,
    /// Duración.
    pub elapsed: Duration,
    /// Bloques.
    pub blocks: usize,
    /// Bytes leídos (rojo + NIR).
    pub bytes_read: u64,
    /// Peticiones de lectura (rojo + NIR).
    pub requests: u64,
    /// Caché al terminar.
    pub cache: CacheStats,
    /// Hilos de cómputo usados.
    pub threads: usize,
    /// Tiempo por etapa.
    pub stages: florast_core::StageTimes,
}

/// Ejecuta NDVI y mide. `heap` devuelve (vivo, pico) y reinicia el pico al
/// llamarse con `true`.
pub fn ndvi_run(run: &NdviRun, heap: &dyn Fn(bool) -> (u64, u64)) -> Result<NdviReport> {
    let engine = Engine::new(EngineOptions {
        compute_threads: run.threads,
        memory: run.memory,
        cache_fraction: run.cache_fraction,
        ..Default::default()
    })?;
    let store = StoreOptions::default();
    let (mut red, mut nir) = engine.io_handle().block_on(async {
        futures::try_join!(
            CogSource::open(&run.red, &store),
            CogSource::open(&run.nir, &store)
        )
    })?;
    if let Some(w) = run.window {
        red = red.with_window(w)?;
        nir = nir.with_window(w)?;
    }
    let params = NdviParams::from_specs(red.spec(), nir.spec());
    let spec = ndvi_output_spec(red.spec());
    let sink = CogWriter::create(
        &run.out,
        spec,
        CogOptions {
            tile_size: run.out_tile,
            compression: run.compression.unwrap_or(CogOptions::default().compression),
            ..Default::default()
        },
    )?;
    let (rs, ns) = (Arc::clone(red.io_stats()), Arc::clone(nir.io_stats()));
    let job = if run.graph {
        let (r, n): (Arc<dyn BlockSource>, Arc<dyn BlockSource>) = (Arc::new(red), Arc::new(nir));
        let g = florast_ops::index::ndvi(&Raster::source(n, 0)?, &Raster::source(r, 0)?);
        map_job(&[g], Box::new(sink))?.0
    } else {
        MapJob::new(
            vec![Arc::new(red), Arc::new(nir)],
            ndvi(params),
            Box::new(sink),
        )?
    };
    let (heap_before, _) = heap(true);
    engine.memory_budget().reset_peak();
    let out = engine.run(job, RunOptions::default())?;
    let (_, heap_peak) = heap(false);
    Ok(NdviReport {
        budget_limit: engine.memory_budget().limit(),
        budget_peak: engine.memory_budget().peak(),
        heap_before,
        heap_peak,
        elapsed: out.elapsed,
        blocks: out.blocks,
        bytes_read: rs.bytes() + ns.bytes(),
        requests: rs.requests() + ns.requests(),
        cache: engine.tile_cache().stats(),
        threads: engine.compute_threads(),
        stages: out.stages,
    })
}

/// Tamaño de un archivo, o 0.
pub fn file_len(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}
