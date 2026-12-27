// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Pruebas de las operaciones: semántica de reductores y reclasificación
//! (valores de NumPy) y cancelación dentro de un focal pesado.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use florast_core::*;
use florast_ops::focal::{Moving, Stat};
use florast_ops::reclass::{Reclassify, Rule};
use florast_ops::reduce::{Count, Max, Mean, Median, Min, Percentile};
use futures::future::BoxFuture;

#[test]
fn reducers_follow_numpy_definitions() {
    // Valores de referencia: numpy.nanmedian / nanpercentile / nanmean.
    let r = |red: &dyn Reducer, v: &[f64]| red.reduce(&mut v.to_vec());
    assert_eq!(r(&Median, &[3.0, 1.0, 2.0]), 2.0);
    assert_eq!(r(&Median, &[4.0, 1.0, 3.0, 2.0]), 2.5);
    assert!(r(&Median, &[]).is_nan());
    assert_eq!(
        r(&Percentile::new(25.0).unwrap(), &[1.0, 2.0, 3.0, 4.0]),
        1.75
    );
    assert_eq!(r(&Percentile::new(90.0).unwrap(), &[10.0, 0.0, 5.0]), 9.0);
    assert_eq!(r(&Percentile::new(0.0).unwrap(), &[7.0, -1.0]), -1.0);
    assert_eq!(r(&Percentile::new(100.0).unwrap(), &[7.0, -1.0]), 7.0);
    assert!(Percentile::new(101.0).is_err());
    assert_eq!(r(&Mean, &[1.0, 2.0, 4.0]), 7.0 / 3.0);
    assert_eq!(r(&Min, &[1.0, -2.0, 4.0]), -2.0);
    assert_eq!(r(&Max, &[1.0, -2.0, 4.0]), 4.0);
    assert_eq!(r(&Count, &[]), 0.0);
    assert_eq!(r(&Count, &[1.0, 1.0]), 2.0);
}

#[test]
fn reclassify_uses_first_matching_rule_and_default() {
    let t = Reclassify::new(
        vec![
            Rule {
                min: 0.0,
                max: 10.0,
                value: 1.0,
            },
            Rule {
                min: 5.0,
                max: 20.0,
                value: 2.0,
            },
            Rule {
                min: 42.0,
                max: 42.0,
                value: 9.0,
            },
        ],
        Some(0.0),
    )
    .unwrap();
    let x = [-1.0, 0.0, 5.0, 10.0, 19.9, 20.0, 42.0, f64::NAN];
    let mut out = [0.0; 8];
    t.apply(&x, &mut out);
    assert_eq!(&out[..7], &[0.0, 1.0, 1.0, 2.0, 2.0, 0.0, 9.0]);
    assert!(out[7].is_nan());
    assert!(
        Reclassify::new(
            vec![Rule {
                min: 2.0,
                max: 1.0,
                value: 0.0
            }],
            None
        )
        .is_err()
    );
}

// ---------- cancelación en un focal pesado ----------

struct Flat(RasterSpec);

struct FlatFetched(Window);
impl Fetched for FlatFetched {
    fn decode(self: Box<Self>, _c: &CancelToken) -> Result<BlockData> {
        BlockData::try_filled::<f32>(1, self.0.height, self.0.width, 1.0)
    }
}
struct FlatPlan(Window);
impl ReadPlan for FlatPlan {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: 0,
            decoded: (self.0.pixels() * 4) as u64,
        }
    }
    fn start(self: Box<Self>, _l: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        let w = self.0;
        Box::pin(async move { Ok(Box::new(FlatFetched(w)) as Box<dyn Fetched>) })
    }
}
impl BlockSource for Flat {
    fn spec(&self) -> &RasterSpec {
        &self.0
    }
    fn plan(&self, w: Window, _c: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(FlatPlan(w)))
    }
}

struct NullSink(RasterSpec);
struct NullEnc;
impl BlockEncoder for NullEnc {
    fn encode(&self, _b: &Block, _c: &CancelToken) -> Result<Vec<u8>> {
        Ok(Vec::new())
    }
    fn cost(&self, _w: Window) -> u64 {
        0
    }
}
impl BlockSink for NullSink {
    fn spec(&self) -> &RasterSpec {
        &self.0
    }
    fn grid(&self) -> ChunkGrid {
        ChunkGrid::new(self.0.width, self.0.height, 1024, 1024).unwrap()
    }
    fn encoder(&self) -> Arc<dyn BlockEncoder> {
        Arc::new(NullEnc)
    }
    fn write(&mut self, _i: usize, _e: Vec<u8>) -> Result<()> {
        Ok(())
    }
    fn commit(self: Box<Self>) -> Result<PathBuf> {
        Ok(PathBuf::from("mem://nulo"))
    }
}

/// Un focal de radio 20 sobre bloques de 1024² tarda segundos por bloque;
/// cancelar a mitad debe terminar en menos de 1 s y liberar la memoria.
#[test]
fn cancel_inside_heavy_focal_is_fast_and_releases_memory() {
    let s = RasterSpec::new(
        4096,
        4096,
        1,
        DType::F32,
        Affine::north_up(0.0, 0.0, 10.0, 10.0),
        Crs::Epsg(32719),
    )
    .unwrap();
    let e = Engine::new(EngineOptions {
        compute_threads: Some(2),
        memory: MemoryLimit::Bytes(512 << 20),
        ..Default::default()
    })
    .unwrap();
    let mut worst = Duration::ZERO;
    for delay_ms in [50u64, 300, 900] {
        let r = Raster::source(Arc::new(Flat(s.clone())), 0)
            .unwrap()
            .focal(Arc::new(Moving {
                stat: Stat::Mean,
                radius: 20,
            }));
        let (job, info) = map_job(&[r], Box::new(NullSink(s.clone()))).unwrap();
        assert_eq!(info.halo, 20);
        let h = e.spawn(job, RunOptions::default()).unwrap();
        std::thread::sleep(Duration::from_millis(delay_ms));
        let t = Instant::now();
        h.cancel();
        let res = h.wait();
        let lat = t.elapsed();
        assert!(matches!(res, Err(FloRastError::Cancelled)), "{res:?}");
        worst = worst.max(lat);
        let t = Instant::now();
        while e.memory_budget().used() != 0 && t.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(e.memory_budget().used(), 0);
    }
    eprintln!("peor latencia de cancelación en focal r=20: {worst:?}");
    assert!(worst < Duration::from_secs(1), "{worst:?}");
}
