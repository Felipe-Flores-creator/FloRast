// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Datos sintéticos para pruebas de memoria y rendimiento.
//!
//! Bandas `u16` con textura (relieve suave + ruido) para que Deflate
//! comprima de forma parecida a una banda real (~2×), y una esquina nodata.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use florast_core::{
    Affine, BlockCtx, BlockData, BlockSource, CancelToken, Crs, DType, Engine, EngineOptions,
    Fetched, MapJob, RasterSpec, ReadCost, ReadPlan, Reservation, Result, RunOptions, SourceCtx,
    Window,
};
use florast_io::{CogOptions, CogWriter};
use futures::future::BoxFuture;
use ndarray::Array3;

/// Valor sintético de la banda `seed` en (fila, col); 0 = nodata.
pub fn value(seed: u64, r: usize, c: usize) -> u16 {
    if r < 200 && c < 300 {
        return 0;
    }
    let mut h = (r as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (c as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ seed.wrapping_mul(0x1656_67B1_9E37_79F9);
    h ^= h >> 29;
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= h >> 32;
    let relief = ((r / 37 + c / 53) % 64) as u64 * 40;
    (500 + seed * 1500 + relief + (h % 200)) as u16
}

struct Synth {
    spec: RasterSpec,
    seed: u64,
}

struct SynthPlan {
    w: Window,
    seed: u64,
}

impl Fetched for SynthPlan {
    fn decode(self: Box<Self>, _c: &CancelToken) -> Result<BlockData> {
        let (w, seed) = (self.w, self.seed);
        Ok(BlockData::U16(Array3::from_shape_fn(
            (1, w.height, w.width),
            |(_, r, c)| value(seed, w.row + r, w.col + c),
        )))
    }
}

impl ReadPlan for SynthPlan {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: 0,
            decoded: (self.w.pixels() * 2) as u64,
        }
    }
    fn start(self: Box<Self>, _load: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        Box::pin(async move { Ok(self as Box<dyn Fetched>) })
    }
}

impl BlockSource for Synth {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }
    fn plan(&self, w: Window, _ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(SynthPlan { w, seed: self.seed }))
    }
}

/// Especificación de las bandas sintéticas.
pub fn spec(size: usize) -> Result<RasterSpec> {
    let mut s = RasterSpec::new(
        size,
        size,
        1,
        DType::U16,
        Affine::north_up(300_000.0, 6_200_000.0, 10.0, 10.0),
        Crs::Epsg(32719),
    )?;
    s.nodata = Some(0.0);
    Ok(s)
}

/// Escribe (si no existen) `red.tif` y `nir.tif` de `size × size` con
/// teselas de `tile`. Devuelve sus rutas.
pub fn ensure_inputs(dir: &Path, size: usize, tile: usize) -> Result<(PathBuf, PathBuf)> {
    std::fs::create_dir_all(dir).map_err(|e| florast_core::FloRastError::io(dir, e))?;
    let red = dir.join(format!("red_{size}_{tile}.tif"));
    let nir = dir.join(format!("nir_{size}_{tile}.tif"));
    let engine = Engine::new(EngineOptions::default())?;
    for (path, seed) in [(&red, 0u64), (&nir, 1u64)] {
        if path.exists() {
            continue;
        }
        let s = spec(size)?;
        let sink = CogWriter::create(
            path,
            s.clone(),
            CogOptions {
                tile_size: tile,
                ..Default::default()
            },
        )?;
        let copy: florast_core::MapFn =
            Arc::new(|inputs: &[florast_core::Block], _ctx: &BlockCtx<'_>| {
                Ok(inputs[0].data.clone())
            });
        let job = MapJob::new(
            vec![Arc::new(Synth { spec: s, seed })],
            copy,
            Box::new(sink),
        )?
        .with_scratch_per_pixel(2);
        engine.run(job, RunOptions::default())?;
    }
    Ok((red, nir))
}
