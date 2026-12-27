// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Utilidades compartidas por las pruebas de integración de `florast-io`.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)]

pub mod http;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use florast_core::*;
use florast_io::{CogOptions, CogWriter};
use futures::future::BoxFuture;
use ndarray::Array3;

pub struct TempDir(pub PathBuf);
impl TempDir {
    pub fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("florast-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    pub fn files(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Valor de la banda `b` en (r, c), con ruido para que Deflate no lo reduzca
/// a casi nada (teselas comprimidas de tamaño realista).
pub fn value(b: usize, r: usize, c: usize) -> u16 {
    let mut h = (r as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (c as u64).wrapping_mul(0xC2B2_AE3D_27D4_EB4F)
        ^ (b as u64 + 1).wrapping_mul(0x1656_67B1_9E37_79F9);
    h ^= h >> 29;
    (1000 + h % 3000) as u16
}

pub struct NoiseSource {
    pub spec: RasterSpec,
}
struct NoisePlan {
    bands: usize,
    w: Window,
}
impl Fetched for NoisePlan {
    fn decode(self: Box<Self>, _c: &CancelToken) -> Result<BlockData> {
        let w = self.w;
        Ok(BlockData::U16(Array3::from_shape_fn(
            (self.bands, w.height, w.width),
            |(b, r, c)| value(b, w.row + r, w.col + c),
        )))
    }
}
impl ReadPlan for NoisePlan {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: 0,
            decoded: (self.w.pixels() * self.bands * 2) as u64,
        }
    }
    fn start(self: Box<Self>, _load: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        Box::pin(async move { Ok(self as Box<dyn Fetched>) })
    }
}
impl BlockSource for NoiseSource {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }
    fn plan(&self, w: Window, _ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(NoisePlan {
            bands: self.spec.bands,
            w,
        }))
    }
}

pub fn spec_u16(w: usize, h: usize, bands: usize) -> RasterSpec {
    let mut s = RasterSpec::new(
        w,
        h,
        bands,
        DType::U16,
        Affine::north_up(300000.0, 6200000.0, 10.0, 10.0),
        Crs::Epsg(32719),
    )
    .unwrap();
    s.nodata = Some(0.0);
    s
}

/// Copia la entrada; `row_sleep` simula un kernel lento que consulta el token.
pub fn identity(row_sleep: Duration) -> MapFn {
    Arc::new(move |inputs: &[Block], ctx: &BlockCtx<'_>| {
        if !row_sleep.is_zero() {
            for _ in 0..ctx.window.height {
                ctx.cancel.check()?;
                std::thread::sleep(row_sleep);
            }
        }
        Ok(inputs[0].data.clone())
    })
}

/// Escribe un COG de ruido `u16` de `w × h × bands` con teselas de `tile`.
pub fn write_noise(e: &Engine, path: &Path, w: usize, h: usize, bands: usize, tile: usize) {
    let s = spec_u16(w, h, bands);
    let sink = CogWriter::create(
        path,
        s.clone(),
        CogOptions {
            tile_size: tile,
            ..Default::default()
        },
    )
    .unwrap();
    let job = MapJob::new(
        vec![Arc::new(NoiseSource { spec: s })],
        identity(Duration::ZERO),
        Box::new(sink),
    )
    .unwrap();
    e.run(job, RunOptions::default()).unwrap();
}

pub struct Lcg(pub u64);
impl Lcg {
    pub fn next(&mut self, max: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % max.max(1)
    }
}
