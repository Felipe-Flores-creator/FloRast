// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Pruebas del warp y del mosaico sin red: invariancia ante el tamaño de
//! bloque y los hilos (incluida la ventana de origen planificada) e
//! identidades exactas.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use florast_core::*;
use florast_warp::{Grid, Mosaic, Resampling, Warp};
use futures::future::BoxFuture;
use ndarray::{Array2, Axis, Slice};
use proptest::prelude::*;

struct Src {
    spec: RasterSpec,
    data: Arc<Array2<u16>>,
}
struct Fetch(Arc<Array2<u16>>, Window);
impl Fetched for Fetch {
    fn decode(self: Box<Self>, _c: &CancelToken) -> Result<BlockData> {
        let w = self.1;
        let mut s = self.0.view();
        s.slice_axis_inplace(Axis(0), Slice::from(w.row..w.row + w.height));
        s.slice_axis_inplace(Axis(1), Slice::from(w.col..w.col + w.width));
        Ok(BlockData::U16(s.to_owned().insert_axis(Axis(0))))
    }
}
struct Plan(Arc<Array2<u16>>, Window);
impl ReadPlan for Plan {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: 0,
            decoded: (self.1.pixels() * 2) as u64,
        }
    }
    fn start(self: Box<Self>, _l: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        let Plan(d, w) = *self;
        Box::pin(async move { Ok(Box::new(Fetch(d, w)) as Box<dyn Fetched>) })
    }
}
impl BlockSource for Src {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }
    fn plan(&self, w: Window, _c: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        assert!(w.col + w.width <= self.spec.width && w.row + w.height <= self.spec.height);
        Ok(Box::new(Plan(Arc::clone(&self.data), w)))
    }
}

/// Fuente sintética: `n × n` px de 10 m en `epsg` con origen `(x0, y0)`;
/// nodata 0 en una franja (para probar los bordes de datos).
fn src(epsg: u32, x0: f64, y0: f64, n: usize, seed: usize) -> Arc<dyn BlockSource> {
    let data = Array2::from_shape_fn((n, n), |(r, c)| {
        if c < n / 10 && r % 7 < 3 {
            0
        } else {
            (1000 + (r * 37 + c * 91 + seed * 13) % 3000) as u16
        }
    });
    Arc::new(Src {
        spec: RasterSpec::new(
            n,
            n,
            1,
            DType::U16,
            Affine::north_up(x0, y0, 10.0, 10.0),
            Crs::Epsg(epsg),
        )
        .unwrap()
        .with_nodata(Some(0.0)),
        data: Arc::new(data),
    })
}

#[derive(Default)]
struct State(Option<Array2<f64>>);
struct Sink {
    spec: RasterSpec,
    grid: ChunkGrid,
    buf: Array2<f64>,
    st: Arc<Mutex<State>>,
}
struct Enc;
impl BlockEncoder for Enc {
    fn encode(&self, b: &Block, _c: &CancelToken) -> Result<Vec<u8>> {
        let w = b.window;
        let mut v: Vec<u8> = [w.col, w.row, w.width, w.height]
            .iter()
            .flat_map(|x| (*x as u64).to_le_bytes())
            .collect();
        for x in b.data.band_to_f64(0)?.iter() {
            v.extend_from_slice(&x.to_le_bytes());
        }
        Ok(v)
    }
    fn cost(&self, w: Window) -> u64 {
        (w.pixels() * 32) as u64
    }
}
impl BlockSink for Sink {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }
    fn grid(&self) -> ChunkGrid {
        self.grid
    }
    fn encoder(&self) -> Arc<dyn BlockEncoder> {
        Arc::new(Enc)
    }
    fn write(&mut self, _i: usize, e: Vec<u8>) -> Result<()> {
        let u = |i: usize| u64::from_le_bytes(e[i * 8..i * 8 + 8].try_into().unwrap()) as usize;
        let (col, row, w, h) = (u(0), u(1), u(2), u(3));
        for r in 0..h {
            for c in 0..w {
                let i = 32 + (r * w + c) * 8;
                self.buf[[row + r, col + c]] = f64::from_le_bytes(e[i..i + 8].try_into().unwrap());
            }
        }
        Ok(())
    }
    fn commit(self: Box<Self>) -> Result<PathBuf> {
        self.st.lock().unwrap().0 = Some(self.buf.clone());
        Ok(PathBuf::from("mem://"))
    }
}

fn run(src: Arc<dyn BlockSource>, bw: usize, bh: usize, threads: usize) -> Array2<f64> {
    let spec = src.spec().clone();
    let st = Arc::new(Mutex::new(State::default()));
    let sink = Sink {
        grid: ChunkGrid::new(spec.width, spec.height, bw, bh).unwrap(),
        buf: Array2::from_elem((spec.height, spec.width), f64::NAN),
        spec,
        st: Arc::clone(&st),
    };
    let e = Engine::new(EngineOptions {
        compute_threads: Some(threads),
        ..Default::default()
    })
    .unwrap();
    let copy: MapFn = Arc::new(|b, _| Ok(b[0].data.clone()));
    e.run(
        MapJob::new(vec![src], copy, Box::new(sink)).unwrap(),
        RunOptions::default(),
    )
    .unwrap();
    st.lock().unwrap().0.take().unwrap()
}

/// Grilla UTM 19S que cruza el borde este de una fuente en UTM 18S.
fn grid19(w: usize, h: usize) -> Grid {
    Grid {
        width: w,
        height: h,
        transform: Affine::north_up(250_000.0, 6_156_000.0, 10.0, 10.0),
        crs: Crs::Epsg(32719),
    }
}

/// Fuente 18S que termina dentro de la grilla 19S.
fn src18(seed: usize) -> Arc<dyn BlockSource> {
    src(32718, 800_000.0, 6_160_000.0, 1200, seed)
}

/// Fuente 19S que cubre la mitad este de la grilla.
fn src19(seed: usize) -> Arc<dyn BlockSource> {
    src(32719, 253_000.0, 6_157_000.0, 900, seed)
}

#[test]
fn same_grid_warp_is_an_exact_copy() {
    let s = src19(1);
    let g = Grid::of(s.spec());
    for rs in [Resampling::Nearest, Resampling::Bilinear, Resampling::Cubic] {
        let w: Arc<dyn BlockSource> = Arc::new(Warp::new(Arc::clone(&s), &g, rs).unwrap());
        let a = run(w, 64, 48, 3);
        let b = run(Arc::clone(&s), 900, 900, 1);
        assert_eq!(a, b, "{rs:?}");
    }
}

#[test]
fn integer_factor_nearest_equals_upsample() {
    let s = src19(2);
    let up: Arc<dyn BlockSource> = Arc::new(Upsample::new(Arc::clone(&s), 2).unwrap());
    let g = Grid::of(up.spec());
    let w: Arc<dyn BlockSource> = Arc::new(Warp::new(s, &g, Resampling::Nearest).unwrap());
    assert_eq!(run(w, 100, 70, 2), run(up, 256, 256, 2));
}

#[test]
fn source_outside_the_grid_gives_nodata_without_reading() {
    let far = src(32719, 900_000.0, 5_000_000.0, 100, 0);
    let w = Warp::new(far, &grid19(300, 200), Resampling::Bilinear).unwrap();
    assert!(w.footprint().is_none());
    let out = run(Arc::new(w), 128, 128, 2);
    assert!(out.iter().all(|&v| v == 0.0));
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 24, .. ProptestConfig::default() })]

    /// Warp 18S→19S y mosaico con 19S: idéntico con cualquier bloque e hilos.
    #[test]
    fn warp_and_mosaic_are_block_and_thread_invariant(
        bw in 1usize..300,
        bh in 1usize..300,
        threads in 1usize..5,
        rs in prop_oneof![Just(Resampling::Nearest), Just(Resampling::Bilinear), Just(Resampling::Cubic)],
        mosaic in proptest::bool::ANY,
    ) {
        let g = grid19(640, 480);
        let build = || -> Arc<dyn BlockSource> {
            let a: Arc<dyn BlockSource> = Arc::new(Warp::new(src18(3), &g, rs).unwrap());
            if mosaic {
                let b: Arc<dyn BlockSource> = Arc::new(Warp::new(src19(4), &g, rs).unwrap());
                Arc::new(Mosaic::new(vec![a, b]).unwrap())
            } else {
                a
            }
        };
        let want = run(build(), 640, 480, 1);
        // Hay datos y hay píxeles sin dato (bordes y franjas de nodata).
        prop_assert!(want.iter().any(|&v| v != 0.0) && want.iter().any(|&v| v == 0.0));
        let got = run(build(), bw, bh, threads);
        let diff: Vec<_> = got.indexed_iter().filter(|(i, v)| **v != want[*i]).map(|(i, v)| (i, *v, want[i])).take(5).collect();
        prop_assert!(diff.is_empty(), "{} distintos; p. ej. {:?}", got.indexed_iter().filter(|(i, v)| **v != want[*i]).count(), diff);
    }
}
