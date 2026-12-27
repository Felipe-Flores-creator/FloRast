// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Pruebas del grafo diferido: semántica, fusión, halos y reducciones,
//! contra una evaluación directa sobre el arreglo completo.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use florast_core::*;
use futures::future::BoxFuture;
use ndarray::{Array2, Array3, ArrayView2, ArrayViewMut2, Axis, Slice};
use proptest::prelude::*;

// ---------- fuente en memoria (f64, una banda) ----------

struct Src {
    spec: RasterSpec,
    data: Arc<Array2<f64>>,
}

struct Fetch {
    data: Arc<Array2<f64>>,
    w: Window,
}

impl Fetched for Fetch {
    fn decode(self: Box<Self>, _c: &CancelToken) -> Result<BlockData> {
        let w = self.w;
        let mut s = self.data.view();
        s.slice_axis_inplace(Axis(0), Slice::from(w.row..w.row + w.height));
        s.slice_axis_inplace(Axis(1), Slice::from(w.col..w.col + w.width));
        Ok(BlockData::F64(s.to_owned().insert_axis(Axis(0))))
    }
}

struct Plan {
    data: Arc<Array2<f64>>,
    w: Window,
}

impl ReadPlan for Plan {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: 0,
            decoded: (self.w.pixels() * 8) as u64,
        }
    }
    fn start(self: Box<Self>, _l: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        let Plan { data, w } = *self;
        Box::pin(async move { Ok(Box::new(Fetch { data, w }) as Box<dyn Fetched>) })
    }
}

impl BlockSource for Src {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }
    fn plan(&self, w: Window, _c: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        assert!(w.col + w.width <= self.spec.width && w.row + w.height <= self.spec.height);
        Ok(Box::new(Plan {
            data: Arc::clone(&self.data),
            w,
        }))
    }
}

fn spec(w: usize, h: usize, bands: usize, dtype: DType, nodata: Option<f64>) -> RasterSpec {
    RasterSpec::new(
        w,
        h,
        bands,
        dtype,
        Affine::north_up(500_000.0, 6_200_000.0, 10.0, 10.0),
        Crs::Epsg(32719),
    )
    .unwrap()
    .with_nodata(nodata)
}

/// Fuente con nodata -9999 (se lee como NaN).
fn src(data: Array2<f64>) -> (Arc<dyn BlockSource>, Array2<f64>) {
    let (h, w) = data.dim();
    let s: Arc<dyn BlockSource> = Arc::new(Src {
        spec: spec(w, h, 1, DType::F64, Some(-9999.0)),
        data: Arc::new(data.clone()),
    });
    let phys = data.mapv(|v| if v == -9999.0 { f64::NAN } else { v });
    (s, phys)
}

// ---------- destino en memoria (varias bandas, cualquier tipo) ----------

#[derive(Default)]
struct State {
    out: Option<Array3<f64>>,
}

struct Sink {
    spec: RasterSpec,
    grid: ChunkGrid,
    buf: Array3<f64>,
    state: Arc<Mutex<State>>,
}

struct Enc;
impl BlockEncoder for Enc {
    fn encode(&self, b: &Block, _c: &CancelToken) -> Result<Vec<u8>> {
        let (bands, _, _) = b.data.dim();
        let w = b.window;
        let mut v = Vec::new();
        for x in [w.col, w.row, w.width, w.height, bands] {
            v.extend_from_slice(&(x as u64).to_le_bytes());
        }
        for k in 0..bands {
            for x in b.data.band_to_f64(k)?.iter() {
                v.extend_from_slice(&x.to_le_bytes());
            }
        }
        Ok(v)
    }
    fn cost(&self, w: Window) -> u64 {
        (w.pixels() * 8 * 8) as u64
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
        let (col, row, w, h, bands) = (u(0), u(1), u(2), u(3), u(4));
        let mut i = 40;
        for k in 0..bands {
            for r in 0..h {
                for c in 0..w {
                    self.buf[[k, row + r, col + c]] =
                        f64::from_le_bytes(e[i..i + 8].try_into().unwrap());
                    i += 8;
                }
            }
        }
        Ok(())
    }
    fn commit(self: Box<Self>) -> Result<PathBuf> {
        self.state.lock().unwrap().out = Some(self.buf.clone());
        Ok(PathBuf::from("mem://salida"))
    }
}

fn sink(s: RasterSpec, bw: usize, bh: usize) -> (Box<dyn BlockSink>, Arc<Mutex<State>>) {
    let st = Arc::new(Mutex::new(State::default()));
    let k = Sink {
        grid: ChunkGrid::new(s.width, s.height, bw, bh).unwrap(),
        buf: Array3::from_elem((s.bands, s.height, s.width), f64::NAN),
        spec: s,
        state: Arc::clone(&st),
    };
    (Box::new(k), st)
}

fn engine(threads: usize) -> Engine {
    Engine::new(EngineOptions {
        compute_threads: Some(threads),
        ..Default::default()
    })
    .unwrap()
}

fn run_graph(
    e: &Engine,
    outs: &[Raster],
    s: RasterSpec,
    bw: usize,
    bh: usize,
) -> Result<(Array3<f64>, GraphInfo)> {
    let (sk, st) = sink(s, bw, bh);
    let (job, info) = map_job(outs, sk)?;
    e.run(job, RunOptions::default())?;
    let out = st.lock().unwrap().out.take().unwrap();
    Ok((out, info))
}

/// Igualdad exacta, con NaN igual a NaN.
fn same(a: f64, b: f64) -> bool {
    (a.is_nan() && b.is_nan()) || a == b
}

fn assert_same(got: ArrayView2<'_, f64>, want: &Array2<f64>, what: &str) {
    assert_eq!(got.dim(), want.dim());
    for ((rc, g), w) in got.indexed_iter().zip(want.iter()) {
        assert!(same(*g, *w), "{what}: en {rc:?} dio {g}, se esperaba {w}");
    }
}

fn pattern(w: usize, h: usize, seed: u64) -> Array2<f64> {
    Array2::from_shape_fn((h, w), |(r, c)| {
        let x = (r as u64 * 7919 + c as u64 * 104_729 + seed * 1_000_003) % 997;
        if x.is_multiple_of(13) {
            -9999.0
        } else {
            (x as f64) - 400.0
        }
    })
}

// ---------- semántica y fusión ----------

#[test]
fn elementwise_semantics_match_direct_evaluation() {
    let (w, h) = (37, 23);
    let (a, pa) = src(pattern(w, h, 1));
    let (b, pb) = src(pattern(w, h, 2));
    let ra = Raster::source(a, 0).unwrap();
    let rb = Raster::source(b, 0).unwrap();
    let nd = (&ra - &rb) / (&ra + &rb);
    let cmp = ra.greater_than(&rb);
    let sel = Raster::select(&ra.less_than(0.0), -&ra, ra.sqrt());
    let isin = ra.is_in(&[1.0, 2.0, 3.0, -397.0]);
    let fill = (&ra / 0.0).fill_nodata(7.5);
    let mm = ra.minimum(&rb).maximum(-100.0);
    let outs = [nd, cmp, sel, isin, fill, mm];
    let want = |k: usize, x: f64, y: f64| -> f64 {
        let nan = f64::NAN;
        let fin = |v: f64| if v.is_finite() { v } else { nan };
        let t = |b: bool| if b { 1.0 } else { 0.0 };
        match k {
            0 => fin(fin(x - y) / fin(x + y)),
            1 => {
                if x.is_nan() || y.is_nan() {
                    nan
                } else {
                    t(x > y)
                }
            }
            2 => {
                if x.is_nan() {
                    nan
                } else if x < 0.0 {
                    -x
                } else {
                    fin(x.sqrt())
                }
            }
            3 => {
                if x.is_nan() {
                    nan
                } else {
                    t([1.0, 2.0, 3.0, -397.0].contains(&x))
                }
            }
            4 => {
                let v = fin(x / 0.0);
                if v.is_nan() { 7.5 } else { v }
            }
            _ => {
                if x.is_nan() || y.is_nan() {
                    nan
                } else {
                    x.min(y).max(-100.0)
                }
            }
        }
    };
    let e = engine(3);
    for (bw, bh) in [(1, 1), (5, 7), (16, 16), (64, 64)] {
        let (got, _) =
            run_graph(&e, &outs, spec(w, h, outs.len(), DType::F64, None), bw, bh).unwrap();
        for k in 0..outs.len() {
            let exp = Array2::from_shape_fn((h, w), |(r, c)| want(k, pa[[r, c]], pb[[r, c]]));
            assert_same(
                got.index_axis(Axis(0), k),
                &exp,
                &format!("salida {k}, bloque {bw}×{bh}"),
            );
        }
    }
}

#[test]
fn shared_subexpressions_are_evaluated_once() {
    let (a, _) = src(pattern(8, 8, 1));
    let (b, _) = src(pattern(8, 8, 2));
    let ra = Raster::source(a, 0).unwrap();
    let rb = Raster::source(b, 0).unwrap();
    let (sk, _) = sink(spec(8, 8, 1, DType::F32, Some(f64::NAN)), 8, 8);
    let (_, info) = map_job(&[(&ra - &rb) / (&ra + &rb)], sk).unwrap();
    // 2 lecturas + resta + suma + división; sin repetir las lecturas.
    assert_eq!(info.registers, 5);
    assert_eq!(info.inputs, 2);
    assert_eq!(info.halo, 0);
}

#[test]
fn scale_offset_is_applied_on_load() {
    let data = Array2::from_shape_fn((4, 5), |(r, c)| (r * 5 + c) as f64);
    let mut s = spec(5, 4, 1, DType::F64, Some(0.0));
    s.scale_offset = vec![ScaleOffset {
        scale: 0.0001,
        offset: -0.1,
    }];
    let source: Arc<dyn BlockSource> = Arc::new(Src {
        spec: s,
        data: Arc::new(data.clone()),
    });
    let r = Raster::source(source, 0).unwrap();
    let (got, _) = run_graph(&engine(1), &[r], spec(5, 4, 1, DType::F64, None), 2, 3).unwrap();
    let want = data.mapv(|v| if v == 0.0 { f64::NAN } else { v * 0.0001 - 0.1 });
    assert_same(got.index_axis(Axis(0), 0), &want, "escala");
}

// ---------- salida entera ----------

#[test]
fn integer_output_rounds_saturates_and_writes_nodata() {
    let data = Array2::from_shape_vec((1, 6), vec![0.4, 0.5, 2.5, -9999.0, 300.0, -3.0]).unwrap();
    let (a, _) = src(data);
    let r = Raster::source(a, 0).unwrap();
    let (got, _) = run_graph(
        &engine(1),
        std::slice::from_ref(&r),
        spec(6, 1, 1, DType::U8, Some(255.0)),
        6,
        1,
    )
    .unwrap();
    // Redondeo al más cercano (lejos de 0 en .5), saturación, nodata 255.
    assert_eq!(
        got.iter().copied().collect::<Vec<_>>(),
        vec![0.0, 1.0, 3.0, 255.0, 255.0, 0.0]
    );
    // Sin nodata declarado, la falta de dato es un error claro.
    let err = run_graph(&engine(1), &[r], spec(6, 1, 1, DType::U8, None), 6, 1).unwrap_err();
    assert!(err.to_string().contains("no declara"), "{err}");
}

// ---------- focales con halo ----------

/// Suma de los vecinos válidos en una ventana de radio `r` (NaN si ninguno).
struct SumNan(usize);

impl FocalKernel for SumNan {
    fn name(&self) -> String {
        format!("SumNan{}", self.0)
    }
    fn radius(&self) -> usize {
        self.0
    }
    fn apply(
        &self,
        input: ArrayView2<'_, f64>,
        mut out: ArrayViewMut2<'_, f64>,
        ctx: &FocalCtx<'_>,
    ) -> Result<()> {
        assert_eq!(ctx.pixel_size, (10.0, 10.0));
        let k = self.0;
        let (h, w) = out.dim();
        for r in 0..h {
            for c in 0..w {
                out[[r, c]] = sum_nan(&input, r, c, k);
            }
        }
        Ok(())
    }
}

fn sum_nan(a: &ArrayView2<'_, f64>, r: usize, c: usize, k: usize) -> f64 {
    let mut acc = 0.0;
    let mut n = 0;
    for dy in 0..=2 * k {
        for dx in 0..=2 * k {
            let v = a[[r + dy, c + dx]];
            if !v.is_nan() {
                acc += v;
                n += 1;
            }
        }
    }
    if n == 0 { f64::NAN } else { acc }
}

/// Referencia: el kernel sobre el arreglo completo rellenado con NaN.
fn focal_ref(a: &Array2<f64>, k: usize) -> Array2<f64> {
    let (h, w) = a.dim();
    let mut p = Array2::from_elem((h + 2 * k, w + 2 * k), f64::NAN);
    p.slice_axis_mut(Axis(0), Slice::from(k..k + h))
        .slice_axis_mut(Axis(1), Slice::from(k..k + w))
        .assign(a);
    let pv = p.view();
    Array2::from_shape_fn((h, w), |(r, c)| sum_nan(&pv, r, c, k))
}

/// Mediana de los válidos (como numpy.nanmedian).
struct Med;
impl Reducer for Med {
    fn name(&self) -> String {
        "Med".into()
    }
    fn reduce(&self, v: &mut [f64]) -> f64 {
        v.sort_by(f64::total_cmp);
        let n = v.len();
        match n {
            0 => f64::NAN,
            _ if n % 2 == 1 => v[n / 2],
            _ => (v[n / 2 - 1] + v[n / 2]) / 2.0,
        }
    }
}

fn med_ref(xs: &[f64]) -> f64 {
    let mut v: Vec<f64> = xs.iter().copied().filter(|x| !x.is_nan()).collect();
    Med.reduce(&mut v)
}

/// Grafo de prueba: focales anidados (halo 1 + 2 = 3) sobre una expresión,
/// combinados con una reducción temporal y una expresión fusionada.
fn complex_graph(a: Raster, b: Raster, c: Raster) -> Raster {
    let diff = &a - &b;
    let f1 = diff.focal(Arc::new(SumNan(1)));
    let f2 = (&f1 * 0.5).focal(Arc::new(SumNan(2)));
    let med = Raster::reduce(&[a.clone(), b, c], Arc::new(Med)).unwrap();
    f2 + med.fill_nodata(0.0)
}

fn complex_ref(pa: &Array2<f64>, pb: &Array2<f64>, pc: &Array2<f64>) -> Array2<f64> {
    let fin = |v: f64| if v.is_finite() { v } else { f64::NAN };
    let diff = ndarray::Zip::from(pa)
        .and(pb)
        .map_collect(|&x, &y| fin(x - y));
    let f1 = focal_ref(&diff, 1).mapv(|v| fin(v * 0.5));
    let f2 = focal_ref(&f1, 2);
    let (h, w) = pa.dim();
    Array2::from_shape_fn((h, w), |(r, cc)| {
        let m = med_ref(&[pa[[r, cc]], pb[[r, cc]], pc[[r, cc]]]);
        fin(f2[[r, cc]] + if m.is_nan() { 0.0 } else { m })
    })
}

#[test]
fn nested_focal_halo_and_reduction_match_reference() {
    let (w, h) = (41, 29);
    let (a, pa) = src(pattern(w, h, 1));
    let (b, pb) = src(pattern(w, h, 2));
    let (c, pc) = src(pattern(w, h, 3));
    let g = complex_graph(
        Raster::source(a, 0).unwrap(),
        Raster::source(b, 0).unwrap(),
        Raster::source(c, 0).unwrap(),
    );
    let want = complex_ref(&pa, &pb, &pc);
    let e = engine(4);
    for (bw, bh) in [(1, 1), (2, 3), (7, 5), (16, 16), (41, 29), (100, 100)] {
        let (got, info) = run_graph(
            &e,
            std::slice::from_ref(&g),
            spec(w, h, 1, DType::F64, None),
            bw,
            bh,
        )
        .unwrap();
        assert_eq!(info.halo, 3);
        assert_eq!(info.focal_stages, 2);
        assert_eq!(info.inputs, 3);
        assert_same(
            got.index_axis(Axis(0), 0),
            &want,
            &format!("bloque {bw}×{bh}"),
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 32, .. ProptestConfig::default() })]

    /// Resultado idéntico con cualquier tamaño de ráster, de bloque y número
    /// de hilos, incluidos bloques de 1 píxel y rásters todo sin dato.
    #[test]
    fn any_grid_and_threads_give_reference_result(
        w in 1usize..48,
        h in 1usize..40,
        bw in 1usize..50,
        bh in 1usize..50,
        threads in 1usize..5,
        seed in 0u64..1000,
        all_nodata in proptest::bool::weighted(0.1),
    ) {
        let mk = |k: u64| {
            if all_nodata {
                Array2::from_elem((h, w), -9999.0)
            } else {
                pattern(w, h, seed + k)
            }
        };
        let (a, pa) = src(mk(0));
        let (b, pb) = src(mk(1));
        let (c, pc) = src(mk(2));
        let g = complex_graph(
            Raster::source(a, 0).unwrap(),
            Raster::source(b, 0).unwrap(),
            Raster::source(c, 0).unwrap(),
        );
        let want = complex_ref(&pa, &pb, &pc);
        let (got, _) = run_graph(
            &engine(threads), &[g], spec(w, h, 1, DType::F64, None), bw, bh,
        ).unwrap();
        for ((rc, g), x) in got.index_axis(Axis(0), 0).indexed_iter().zip(want.iter()) {
            prop_assert!(same(*g, *x), "en {:?}: {} ≠ {}", rc, g, x);
        }
    }
}

// ---------- validación y memoria ----------

#[test]
fn band_out_of_range_and_band_count_mismatch_are_clear_errors() {
    let (a, _) = src(pattern(4, 4, 1));
    let err = Raster::source(Arc::clone(&a), 1).unwrap_err();
    assert!(err.to_string().contains("banda 1"), "{err}");
    let r = Raster::source(a, 0).unwrap();
    let (sk, _) = sink(spec(4, 4, 2, DType::F64, None), 4, 4);
    let err = map_job(&[r], sk).err().unwrap();
    assert!(err.to_string().contains("2 bandas"), "{err}");
}

#[test]
fn focal_scratch_is_reserved_and_tight_budget_still_completes() {
    let (w, h) = (96, 80);
    let (a, pa) = src(pattern(w, h, 5));
    let g = Raster::source(a, 0)
        .unwrap()
        .focal(Arc::new(SumNan(2)))
        .focal(Arc::new(SumNan(1)));
    let want = focal_ref(&focal_ref(&pa, 2), 1);
    // Un bloque de 16×16 con halo 3 cuesta del orden de decenas de KiB.
    let e = Engine::new(EngineOptions {
        compute_threads: Some(4),
        memory: MemoryLimit::Bytes(256 * 1024),
        ..Default::default()
    })
    .unwrap();
    let (got, info) = run_graph(
        &e,
        std::slice::from_ref(&g),
        spec(w, h, 1, DType::F64, None),
        16,
        16,
    )
    .unwrap();
    assert_eq!(info.halo, 3);
    assert_same(got.index_axis(Axis(0), 0), &want, "presupuesto ajustado");
    assert!(e.memory_budget().peak() <= 256 * 1024);
    // Un bloque cuyo costo (incluidas las áreas focales) no cabe: error claro.
    let small = Engine::new(EngineOptions {
        compute_threads: Some(1),
        memory: MemoryLimit::Bytes(64 * 1024),
        cache_fraction: 0.0,
        ..Default::default()
    })
    .unwrap();
    let err = run_graph(&small, &[g], spec(w, h, 1, DType::F64, None), 96, 80).unwrap_err();
    assert!(matches!(err, FloRastError::OutOfMemory { .. }), "{err}");
}

// ---------- adaptador de remuestreo ----------

#[test]
fn upsample_matches_pixel_repetition_for_any_block_grid() {
    let (w0, h0, f) = (13, 9, 3);
    let (a, pa) = src(pattern(w0, h0, 4));
    let up: Arc<dyn BlockSource> = Arc::new(Upsample::new(a, f).unwrap());
    assert_eq!((up.spec().width, up.spec().height), (w0 * f, h0 * f));
    assert_eq!(up.spec().transform.0[1], 10.0 / f as f64);
    let want = Array2::from_shape_fn((h0 * f, w0 * f), |(r, c)| pa[[r / f, c / f]]);
    let r = Raster::source(up, 0).unwrap();
    let mut s = spec(w0 * f, h0 * f, 1, DType::F64, None);
    s.transform = Affine::north_up(500_000.0, 6_200_000.0, 10.0 / 3.0, 10.0 / 3.0);
    for (bw, bh) in [(1, 1), (4, 5), (7, 7), (16, 3), (64, 64)] {
        let (got, _) = run_graph(&engine(2), std::slice::from_ref(&r), s.clone(), bw, bh).unwrap();
        assert_same(
            got.index_axis(Axis(0), 0),
            &want,
            &format!("bloque {bw}×{bh}"),
        );
    }
}

// ---------- pila leída por etapas ----------

/// Envoltorio que simula una fuente remota: cada bloque declara una carga
/// y un decodificado grandes (teselas completas) y retiene la reserva de
/// carga hasta decodificar. Cuenta las cargas simultáneas.
struct Heavy {
    inner: Arc<dyn BlockSource>,
    load: u64,
    decoded: u64,
    live: Arc<std::sync::atomic::AtomicUsize>,
    max_live: Arc<std::sync::atomic::AtomicUsize>,
}
struct HeavyPlan {
    inner: Box<dyn ReadPlan>,
    load: u64,
    decoded: u64,
    live: Arc<std::sync::atomic::AtomicUsize>,
    max_live: Arc<std::sync::atomic::AtomicUsize>,
}
struct HeavyFetched {
    inner: Box<dyn Fetched>,
    _load: Reservation,
    live: Arc<std::sync::atomic::AtomicUsize>,
}
impl Fetched for HeavyFetched {
    fn decode(self: Box<Self>, c: &CancelToken) -> Result<BlockData> {
        let r = self.inner.decode(c);
        self.live.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        r
    }
}
impl ReadPlan for HeavyPlan {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: self.load,
            decoded: self.decoded,
        }
    }
    fn start(self: Box<Self>, mut l: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        use std::sync::atomic::Ordering::SeqCst;
        let HeavyPlan {
            inner,
            live,
            max_live,
            ..
        } = *self;
        let n = live.fetch_add(1, SeqCst) + 1;
        max_live.fetch_max(n, SeqCst);
        // La carga se retiene hasta decodificar, como una tesela leída.
        let f = match l.split(0) {
            Ok(z) => inner.start(z),
            Err(e) => return Box::pin(async move { Err(e) }),
        };
        Box::pin(async move {
            let inner = f.await?;
            Ok(Box::new(HeavyFetched {
                inner,
                _load: l,
                live,
            }) as Box<dyn Fetched>)
        })
    }
}
impl BlockSource for Heavy {
    fn spec(&self) -> &RasterSpec {
        self.inner.spec()
    }
    fn plan(&self, w: Window, c: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(HeavyPlan {
            inner: self.inner.plan(w, c)?,
            load: self.load,
            decoded: self.decoded,
            live: Arc::clone(&self.live),
            max_live: Arc::clone(&self.max_live),
        }))
    }
}

#[test]
fn stack_streams_members_and_fits_where_parallel_loads_do_not() {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let (w, h, n) = (96, 80, 20);
    const MIB: u64 = 1024 * 1024;
    let live = Arc::new(AtomicUsize::new(0));
    let max_live = Arc::new(AtomicUsize::new(0));
    let mut members: Vec<Arc<dyn BlockSource>> = Vec::new();
    let mut phys = Vec::new();
    for i in 0..n {
        let (s, p) = src(pattern(w, h, 10 + i as u64));
        members.push(Arc::new(Heavy {
            inner: s,
            load: 2 * MIB,
            decoded: 2 * MIB,
            live: Arc::clone(&live),
            max_live: Arc::clone(&max_live),
        }));
        phys.push(p);
    }
    let want = Array2::from_shape_fn((h, w), |(r, c)| {
        let xs: Vec<f64> = phys.iter().map(|p| p[[r, c]]).collect();
        med_ref(&xs)
    });
    let limit = 12 * MIB;
    let mk = |threads: usize| {
        Engine::new(EngineOptions {
            compute_threads: Some(threads),
            memory: MemoryLimit::Bytes(limit),
            ..Default::default()
        })
        .unwrap()
    };
    // En paralelo: 20 × (2 + 2) MiB por bloque no caben en 12 MiB.
    let par: Vec<Raster> = members
        .iter()
        .map(|m| Raster::source(Arc::clone(m), 0).unwrap())
        .collect();
    let g = Raster::reduce(&par, Arc::new(Med)).unwrap();
    let err = run_graph(&mk(4), &[g], spec(w, h, 1, DType::F64, None), 32, 32).unwrap_err();
    assert!(matches!(err, FloRastError::OutOfMemory { .. }), "{err}");
    // Con la pila: una carga a la vez por bloque.
    let stack: Arc<dyn BlockSource> = Arc::new(Stack::new(members).unwrap());
    assert_eq!(stack.spec().bands, n);
    let seq: Vec<Raster> = (0..n)
        .map(|k| Raster::source(Arc::clone(&stack), k).unwrap())
        .collect();
    let g = Raster::reduce(&seq, Arc::new(Med)).unwrap();
    for (bw, bh, threads) in [(32, 32, 4), (17, 80, 2), (96, 80, 1)] {
        max_live.store(0, SeqCst);
        let e = mk(threads);
        let (got, info) = run_graph(
            &e,
            std::slice::from_ref(&g),
            spec(w, h, 1, DType::F64, None),
            bw,
            bh,
        )
        .unwrap();
        assert_eq!(info.inputs, 1, "la pila es una sola entrada");
        assert_same(got.index_axis(Axis(0), 0), &want, "mediana con la pila");
        assert!(e.memory_budget().peak() <= limit);
        // Cada bloque en vuelo carga como mucho un miembro a la vez.
        let blocks_in_flight = (limit / (4 * MIB)) as usize;
        assert!(
            max_live.load(SeqCst) <= blocks_in_flight,
            "{}",
            max_live.load(SeqCst)
        );
        assert_eq!(live.load(SeqCst), 0);
    }
}

#[test]
fn stack_rejects_mismatched_members() {
    let (a, _) = src(pattern(10, 10, 1));
    let b: Arc<dyn BlockSource> = Arc::new(Src {
        spec: spec(10, 10, 1, DType::F32, Some(-9999.0)),
        data: Arc::new(pattern(10, 10, 2)),
    });
    let err = Stack::new(vec![a, b]).unwrap_err();
    assert!(err.to_string().contains("miembro 1"), "{err}");
    assert!(Stack::new(vec![]).is_err());
}

/// Fuente lenta: cada carga tarda 40 ms (simula la red).
struct Slow(Arc<dyn BlockSource>);
struct SlowPlan(Box<dyn ReadPlan>);
impl ReadPlan for SlowPlan {
    fn cost(&self) -> ReadCost {
        self.0.cost()
    }
    fn start(self: Box<Self>, l: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        let f = self.0.start(l);
        Box::pin(async move {
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            f.await
        })
    }
}
impl BlockSource for Slow {
    fn spec(&self) -> &RasterSpec {
        self.0.spec()
    }
    fn plan(&self, w: Window, c: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(SlowPlan(self.0.plan(w, c)?)))
    }
}

#[test]
fn cancel_during_sequential_reads_is_fast_and_releases_memory() {
    // 30 miembros × 40 ms: cada bloque tarda ≥ 1,2 s en leerse.
    let members: Vec<Arc<dyn BlockSource>> = (0..30)
        .map(|i| Arc::new(Slow(src(pattern(64, 64, i)).0)) as Arc<dyn BlockSource>)
        .collect();
    let stack: Arc<dyn BlockSource> = Arc::new(Stack::new(members).unwrap());
    let series: Vec<Raster> = (0..30)
        .map(|k| Raster::source(Arc::clone(&stack), k).unwrap())
        .collect();
    let g = Raster::reduce(&series, Arc::new(Med)).unwrap();
    let mut worst = std::time::Duration::ZERO;
    for after in [100u64, 300, 700] {
        let e = engine(4);
        let (sk, _st) = sink(spec(64, 64, 1, DType::F64, None), 32, 32);
        let (job, _) = map_job(std::slice::from_ref(&g), sk).unwrap();
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(after));
            c2.cancel();
            std::time::Instant::now()
        });
        let r = e.run(
            job,
            RunOptions {
                cancel,
                ..Default::default()
            },
        );
        let done = std::time::Instant::now();
        let fired = t.join().unwrap();
        assert!(
            matches!(r, Err(FloRastError::Cancelled)),
            "{after} ms: {r:?}"
        );
        worst = worst.max(done.saturating_duration_since(fired));
        assert_eq!(e.memory_budget().used(), 0, "memoria liberada");
    }
    eprintln!("latencia de cancelación con lecturas secuenciales: {worst:?}");
    assert!(worst < std::time::Duration::from_millis(500), "{worst:?}");
}
