// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Pruebas del motor: exactitud con cualquier bloque/hilos, cancelación,
//! errores y panics. Usan fuentes y destinos en memoria.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use florast_core::*;
use futures::future::BoxFuture;
use ndarray::{Array2, Array3};

// ---------- fuente en memoria ----------

#[derive(Clone, Default)]
struct Behaviour {
    /// Retardo de cada lectura (simula red).
    fetch_delay: Duration,
    /// Lectura que no termina nunca (red colgada).
    hang: bool,
    /// Bloque (por columna inicial, fila inicial) que falla.
    fail_at: Option<(usize, usize)>,
    /// Bloque cuya lectura hace panic.
    panic_at: Option<(usize, usize)>,
}

struct MemSource {
    spec: RasterSpec,
    data: Arc<Array2<u16>>,
    b: Behaviour,
}

struct MemFetched {
    data: Arc<Array2<u16>>,
    w: Window,
}

impl Fetched for MemFetched {
    fn decode(self: Box<Self>, _c: &CancelToken) -> Result<BlockData> {
        let w = self.w;
        let mut s = self.data.view();
        s.slice_axis_inplace(
            ndarray::Axis(0),
            ndarray::Slice::from(w.row..w.row + w.height),
        );
        s.slice_axis_inplace(
            ndarray::Axis(1),
            ndarray::Slice::from(w.col..w.col + w.width),
        );
        Ok(BlockData::U16(s.to_owned().insert_axis(ndarray::Axis(0))))
    }
}

struct MemPlan {
    data: Arc<Array2<u16>>,
    w: Window,
    b: Behaviour,
}

impl ReadPlan for MemPlan {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: 0,
            decoded: (self.w.pixels() * 2) as u64,
        }
    }
    fn start(self: Box<Self>, _load: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        let MemPlan { data, w, b } = *self;
        Box::pin(async move {
            if b.hang {
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
            if !b.fetch_delay.is_zero() {
                tokio::time::sleep(b.fetch_delay).await;
            }
            if b.fail_at == Some((w.col, w.row)) {
                return Err(FloRastError::Network {
                    url: "mem://prueba".into(),
                    message: "conexión reiniciada".into(),
                    source: None,
                });
            }
            if b.panic_at == Some((w.col, w.row)) {
                panic!("panic simulado en lectura");
            }
            Ok(Box::new(MemFetched { data, w }) as Box<dyn Fetched>)
        })
    }
}

impl BlockSource for MemSource {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }
    fn plan(&self, w: Window, _ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(MemPlan {
            data: Arc::clone(&self.data),
            w,
            b: self.b.clone(),
        }))
    }
}

fn spec(w: usize, h: usize, dtype: DType) -> RasterSpec {
    RasterSpec::new(
        w,
        h,
        1,
        dtype,
        Affine::north_up(0.0, 0.0, 1.0, 1.0),
        Crs::Epsg(32719),
    )
    .unwrap()
}

fn source(w: usize, h: usize, b: Behaviour) -> Arc<dyn BlockSource> {
    let data = Array2::from_shape_fn((h, w), |(r, c)| ((r * 31 + c * 17) % 4000) as u16);
    Arc::new(MemSource {
        spec: spec(w, h, DType::U16),
        data: Arc::new(data),
        b,
    })
}

// ---------- destino en memoria ----------

#[derive(Default)]
struct SinkState {
    out: Option<Array2<f64>>,
    committed: bool,
    dropped_uncommitted: bool,
    writes: usize,
}

struct MemSink {
    spec: RasterSpec,
    grid: ChunkGrid,
    buf: Array2<f64>,
    state: Arc<Mutex<SinkState>>,
    done: bool,
    /// Escritura que falla como un disco lleno.
    disk_full_at: Option<usize>,
}

struct MemEncoder;
impl BlockEncoder for MemEncoder {
    fn encode(&self, block: &Block, _c: &CancelToken) -> Result<Vec<u8>> {
        let a = block.data.band_to_f64(0)?;
        let w = block.window;
        let mut v = Vec::new();
        for x in [w.col, w.row, w.width, w.height] {
            v.extend_from_slice(&(x as u64).to_le_bytes());
        }
        for x in a.iter() {
            v.extend_from_slice(&x.to_le_bytes());
        }
        Ok(v)
    }
    fn cost(&self, w: Window) -> u64 {
        // band_to_f64 + vector de salida (que crece duplicando su capacidad).
        (w.pixels() * 8 + 2 * (32 + w.pixels() * 8)) as u64
    }
}

impl BlockSink for MemSink {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }
    fn grid(&self) -> ChunkGrid {
        self.grid
    }
    fn encoder(&self) -> Arc<dyn BlockEncoder> {
        Arc::new(MemEncoder)
    }
    fn write(&mut self, index: usize, enc: Vec<u8>) -> Result<()> {
        if self.disk_full_at == Some(index) {
            return Err(FloRastError::io(
                "mem://salida",
                std::io::Error::from(std::io::ErrorKind::StorageFull),
            ));
        }
        assert_eq!(
            Some(index),
            (self.state.lock().unwrap().writes..).next(),
            "orden"
        );
        let u = |i: usize| u64::from_le_bytes(enc[i * 8..i * 8 + 8].try_into().unwrap()) as usize;
        let (col, row, w, h) = (u(0), u(1), u(2), u(3));
        for r in 0..h {
            for c in 0..w {
                let i = 32 + (r * w + c) * 8;
                self.buf[[row + r, col + c]] =
                    f64::from_le_bytes(enc[i..i + 8].try_into().unwrap());
            }
        }
        self.state.lock().unwrap().writes += 1;
        Ok(())
    }
    fn commit(mut self: Box<Self>) -> Result<PathBuf> {
        let mut s = self.state.lock().unwrap();
        s.out = Some(self.buf.clone());
        s.committed = true;
        self.done = true;
        Ok(PathBuf::from("mem://salida"))
    }
}

impl Drop for MemSink {
    fn drop(&mut self) {
        if !self.done {
            self.state.lock().unwrap().dropped_uncommitted = true;
        }
    }
}

fn sink(w: usize, h: usize, bw: usize, bh: usize) -> (Box<dyn BlockSink>, Arc<Mutex<SinkState>>) {
    let state = Arc::new(Mutex::new(SinkState::default()));
    let s = MemSink {
        spec: spec(w, h, DType::F64),
        grid: ChunkGrid::new(w, h, bw, bh).unwrap(),
        buf: Array2::from_elem((h, w), f64::NAN),
        state: Arc::clone(&state),
        done: false,
        disk_full_at: None,
    };
    (Box::new(s), state)
}

fn sink_disk_full_at(
    w: usize,
    h: usize,
    bw: usize,
    bh: usize,
    at: usize,
) -> (Box<dyn BlockSink>, Arc<Mutex<SinkState>>) {
    let state = Arc::new(Mutex::new(SinkState::default()));
    let s = MemSink {
        spec: spec(w, h, DType::F64),
        grid: ChunkGrid::new(w, h, bw, bh).unwrap(),
        buf: Array2::from_elem((h, w), f64::NAN),
        state: Arc::clone(&state),
        done: false,
        disk_full_at: Some(at),
    };
    (Box::new(s), state)
}

/// `2·x + 1` en f64. `row_sleep`: pausa por fila (kernel largo que consulta el token).
fn affine_map(row_sleep: Duration, panic_at: Option<(usize, usize)>) -> MapFn {
    Arc::new(move |inputs: &[Block], ctx: &BlockCtx<'_>| {
        if panic_at == Some((ctx.window.col, ctx.window.row)) {
            panic!("panic simulado en kernel");
        }
        let a = inputs[0].data.band_to_f64(0)?;
        let mut out = Array3::<f64>::zeros((1, a.nrows(), a.ncols()));
        for r in 0..a.nrows() {
            ctx.cancel.check()?;
            if !row_sleep.is_zero() {
                std::thread::sleep(row_sleep);
            }
            for c in 0..a.ncols() {
                out[[0, r, c]] = 2.0 * a[[r, c]] + 1.0;
            }
        }
        Ok(BlockData::F64(out))
    })
}

fn engine(threads: usize) -> Engine {
    Engine::new(EngineOptions {
        compute_threads: Some(threads),
        ..Default::default()
    })
    .unwrap()
}

fn engine_with_memory(threads: usize, limit: u64) -> Engine {
    Engine::new(EngineOptions {
        compute_threads: Some(threads),
        memory: MemoryLimit::Bytes(limit),
        ..Default::default()
    })
    .unwrap()
}

fn expected(w: usize, h: usize) -> Array2<f64> {
    Array2::from_shape_fn((h, w), |(r, c)| {
        2.0 * (((r * 31 + c * 17) % 4000) as f64) + 1.0
    })
}

// ---------- exactitud ----------

#[test]
fn identical_result_for_any_block_size_and_thread_count() {
    let (w, h) = (123, 77);
    let want = expected(w, h);
    for threads in [1, 2, 8] {
        let e = engine(threads);
        for (bw, bh) in [(1, 1), (7, 5), (16, 16), (64, 33), (123, 77), (300, 300)] {
            let (sk, st) = sink(w, h, bw, bh);
            let job = MapJob::new(
                vec![source(w, h, Behaviour::default())],
                affine_map(Duration::ZERO, None),
                sk,
            )
            .unwrap();
            let out = e.run(job, RunOptions::default()).unwrap();
            assert_eq!(out.blocks, ChunkGrid::new(w, h, bw, bh).unwrap().len());
            let got = st.lock().unwrap().out.clone().unwrap();
            assert_eq!(got, want, "hilos={threads} bloque={bw}×{bh}");
        }
    }
}

#[test]
fn spawn_returns_immediately_and_reports_progress() {
    let e = engine(2);
    let (sk, _) = sink(64, 64, 8, 8);
    let job = MapJob::new(
        vec![source(
            64,
            64,
            Behaviour {
                fetch_delay: Duration::from_millis(20),
                ..Default::default()
            },
        )],
        affine_map(Duration::ZERO, None),
        sk,
    )
    .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let c2 = Arc::clone(&calls);
    let t0 = Instant::now();
    let h = e
        .spawn(
            job,
            RunOptions {
                progress: Some(Arc::new(move |_p: &Progress| {
                    c2.fetch_add(1, Ordering::Relaxed);
                })),
                ..Default::default()
            },
        )
        .unwrap();
    let spawn_time = t0.elapsed();
    assert!(
        spawn_time < Duration::from_millis(50),
        "spawn tardó {spawn_time:?}"
    );
    let out = h.wait().unwrap();
    assert_eq!(out.blocks, 64);
    let n = calls.load(Ordering::Relaxed);
    // Limitado a ~10 Hz (más los eventos forzados de inicio/fin).
    let max_calls = (out.elapsed.as_millis() / 100) as usize + 6;
    assert!(
        n >= 2 && n <= max_calls,
        "callbacks de progreso: {n} (máx {max_calls})"
    );
}

// ---------- cancelación ----------

/// Generador determinista (LCG) para instantes "aleatorios" reproducibles.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self, max: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % max.max(1)
    }
}

#[test]
fn cancellation_latency_under_one_second_hundreds_of_times() {
    let e = engine(4);
    let mut rng = Lcg(42);
    let mut worst = Duration::ZERO;
    let runs = 200;
    for i in 0..runs {
        // Alterna situaciones: lecturas lentas, kernels largos, ambos.
        let fetch_delay = Duration::from_millis(if i % 2 == 0 { rng.next(40) } else { 0 });
        let row_sleep = Duration::from_micros(if i % 3 == 0 { 0 } else { 500 + rng.next(1500) });
        let (sk, st) = sink(256, 256, 64, 64);
        let job = MapJob::new(
            vec![source(
                256,
                256,
                Behaviour {
                    fetch_delay,
                    ..Default::default()
                },
            )],
            affine_map(row_sleep, None),
            sk,
        )
        .unwrap();
        let cancel = CancelToken::new();
        let h = e
            .spawn(
                job,
                RunOptions {
                    cancel: cancel.clone(),
                    progress: None,
                },
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(rng.next(120)));
        let t = Instant::now();
        cancel.cancel();
        let r = h.wait();
        let lat = t.elapsed();
        worst = worst.max(lat);
        let s = st.lock().unwrap();
        match r {
            Err(FloRastError::Cancelled) => {
                assert!(
                    !s.committed && s.dropped_uncommitted,
                    "corrida {i}: salida parcial no descartada"
                );
            }
            Ok(_) => assert!(s.committed, "corrida {i}"), // terminó antes de cancelar
            Err(other) => panic!("corrida {i}: error inesperado {other}"),
        }
        assert!(
            lat < Duration::from_secs(1),
            "corrida {i}: latencia de cancelación {lat:?}"
        );
    }
    eprintln!("peor latencia de cancelación en {runs} corridas: {worst:?}");
}

#[test]
fn cancellation_aborts_hung_network_reads() {
    let e = engine(2);
    let (sk, st) = sink(128, 128, 32, 32);
    let job = MapJob::new(
        vec![source(
            128,
            128,
            Behaviour {
                hang: true,
                ..Default::default()
            },
        )],
        affine_map(Duration::ZERO, None),
        sk,
    )
    .unwrap();
    let h = e.spawn(job, RunOptions::default()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    let t = Instant::now();
    h.cancel();
    assert!(matches!(h.wait(), Err(FloRastError::Cancelled)));
    assert!(
        t.elapsed() < Duration::from_secs(1),
        "latencia {:?}",
        t.elapsed()
    );
    assert!(st.lock().unwrap().dropped_uncommitted);
}

#[test]
fn dropping_the_handle_cancels_the_job() {
    let e = engine(2);
    let (sk, st) = sink(128, 128, 32, 32);
    let job = MapJob::new(
        vec![source(
            128,
            128,
            Behaviour {
                hang: true,
                ..Default::default()
            },
        )],
        affine_map(Duration::ZERO, None),
        sk,
    )
    .unwrap();
    drop(e.spawn(job, RunOptions::default()).unwrap());
    let t = Instant::now();
    while !st.lock().unwrap().dropped_uncommitted {
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "el trabajo no se detuvo"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

// ---------- errores y panics ----------

#[test]
fn source_error_is_reported_with_context_and_output_discarded() {
    let e = engine(2);
    let (sk, st) = sink(100, 100, 25, 25);
    let job = MapJob::new(
        vec![source(
            100,
            100,
            Behaviour {
                fail_at: Some((50, 25)),
                ..Default::default()
            },
        )],
        affine_map(Duration::ZERO, None),
        sk,
    )
    .unwrap();
    let err = e.run(job, RunOptions::default()).unwrap_err();
    assert!(matches!(err, FloRastError::Network { .. }), "{err}");
    assert!(err.to_string().contains("conexión reiniciada"));
    let s = st.lock().unwrap();
    assert!(!s.committed && s.dropped_uncommitted);
}

#[test]
fn panics_in_reads_and_kernels_become_errors() {
    let e = engine(2);
    for (read_panic, kernel_panic) in [(Some((25, 0)), None), (None, Some((0, 50)))] {
        let (sk, st) = sink(100, 100, 25, 25);
        let job = MapJob::new(
            vec![source(
                100,
                100,
                Behaviour {
                    panic_at: read_panic,
                    ..Default::default()
                },
            )],
            affine_map(Duration::ZERO, kernel_panic),
            sk,
        )
        .unwrap();
        let err = e.run(job, RunOptions::default()).unwrap_err();
        assert!(matches!(err, FloRastError::Internal { .. }), "{err}");
        assert!(err.to_string().contains("panic simulado"), "{err}");
        assert!(st.lock().unwrap().dropped_uncommitted);
    }
    // El motor sigue funcionando después de los panics.
    let (sk, _) = sink(10, 10, 5, 5);
    let job = MapJob::new(
        vec![source(10, 10, Behaviour::default())],
        affine_map(Duration::ZERO, None),
        sk,
    )
    .unwrap();
    assert!(e.run(job, RunOptions::default()).is_ok());
}

#[test]
fn panicking_progress_callback_does_not_break_the_job() {
    let e = engine(2);
    let (sk, st) = sink(64, 64, 16, 16);
    let job = MapJob::new(
        vec![source(64, 64, Behaviour::default())],
        affine_map(Duration::ZERO, None),
        sk,
    )
    .unwrap();
    let cb: ProgressFn = Arc::new(|_p: &Progress| panic!("callback defectuoso"));
    assert!(
        e.run(
            job,
            RunOptions {
                progress: Some(cb),
                ..Default::default()
            }
        )
        .is_ok()
    );
    assert!(st.lock().unwrap().committed);
}

#[test]
fn mismatched_grids_are_rejected_before_reading() {
    let (sk, _) = sink(100, 100, 10, 10);
    let err = MapJob::new(
        vec![source(99, 100, Behaviour::default())],
        affine_map(Duration::ZERO, None),
        sk,
    )
    .err()
    .unwrap();
    assert!(matches!(err, FloRastError::InvalidInput(_)), "{err}");
}

#[test]
fn default_thread_count_leaves_one_core_free() {
    let n = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    assert_eq!(default_compute_threads(), n.saturating_sub(1).max(1));
}

// ---------- memoria ----------

/// Costo de un bloque de `px` píxeles con una entrada u16 y salida f64, según
/// el motor: máx(lectura, cálculo, codificación).
fn block_cost(px: u64) -> u64 {
    let decoded = 2 * px;
    let scratch = 8 * px; // 8 bytes por banda de entrada (valor por defecto)
    let out = 8 * px;
    let enc = 8 * px + 2 * (32 + 8 * px);
    decoded.max(decoded + scratch + out).max(out + enc)
}

#[test]
fn tight_budget_still_completes_with_identical_result() {
    let (w, h, bw, bh) = (200, 150, 32, 32);
    let want = expected(w, h);
    // Exactamente un bloque de trabajo: los bloques pasan de a uno.
    let limit = block_cost((bw * bh) as u64);
    for threads in [1, 4] {
        let e = engine_with_memory(threads, limit);
        let (sk, st) = sink(w, h, bw, bh);
        let job = MapJob::new(
            vec![source(w, h, Behaviour::default())],
            affine_map(Duration::ZERO, None),
            sk,
        )
        .unwrap();
        e.run(job, RunOptions::default()).unwrap();
        assert_eq!(st.lock().unwrap().out.clone().unwrap(), want);
        let b = e.memory_budget();
        assert!(b.peak() <= limit, "pico {} > límite {limit}", b.peak());
        assert_eq!(b.used(), 0, "reservas sin liberar");
    }
}

#[test]
fn block_larger_than_budget_is_a_clear_error() {
    let e = engine_with_memory(2, 10_000);
    let (sk, st) = sink(100, 100, 50, 50);
    let job = MapJob::new(
        vec![source(100, 100, Behaviour::default())],
        affine_map(Duration::ZERO, None),
        sk,
    )
    .unwrap();
    let err = e.run(job, RunOptions::default()).unwrap_err();
    assert!(matches!(err, FloRastError::OutOfMemory { .. }), "{err}");
    let msg = err.to_string();
    assert!(msg.contains("Aumente el límite"), "{msg}");
    assert!(st.lock().unwrap().dropped_uncommitted);
    assert_eq!(e.memory_budget().used(), 0);
}

#[test]
fn budget_is_shared_between_jobs_and_waiting_job_cancels_fast() {
    let (bw, bh) = (64, 64);
    let limit = block_cost((bw * bh) as u64);
    let e = engine_with_memory(2, limit);
    // Trabajo A: ocupa el presupuesto con una lectura colgada.
    let (ska, _) = sink(128, 128, bw, bh);
    let a = MapJob::new(
        vec![source(
            128,
            128,
            Behaviour {
                hang: true,
                ..Default::default()
            },
        )],
        affine_map(Duration::ZERO, None),
        ska,
    )
    .unwrap();
    let ha = e.spawn(a, RunOptions::default()).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(e.memory_budget().used(), limit);
    // Trabajo B: espera memoria; no avanza mientras A la retiene.
    let (skb, stb) = sink(128, 128, bw, bh);
    let b = MapJob::new(
        vec![source(128, 128, Behaviour::default())],
        affine_map(Duration::ZERO, None),
        skb,
    )
    .unwrap();
    let hb = e.spawn(b, RunOptions::default()).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!hb.is_finished());
    assert_eq!(hb.progress().blocks_done, 0);
    let t = Instant::now();
    hb.cancel();
    assert!(matches!(hb.wait(), Err(FloRastError::Cancelled)));
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert!(stb.lock().unwrap().dropped_uncommitted);
    ha.cancel();
    assert!(matches!(ha.wait(), Err(FloRastError::Cancelled)));
    assert_eq!(e.memory_budget().used(), 0);
}

#[test]
fn reservations_are_released_after_errors_and_cancellation() {
    let e = engine(4);
    let (sk, _) = sink(100, 100, 25, 25);
    let job = MapJob::new(
        vec![source(
            100,
            100,
            Behaviour {
                fail_at: Some((50, 50)),
                fetch_delay: Duration::from_millis(5),
                ..Default::default()
            },
        )],
        affine_map(Duration::ZERO, None),
        sk,
    )
    .unwrap();
    assert!(e.run(job, RunOptions::default()).is_err());
    // Las tareas hermanas terminan dentro del plazo de vaciado.
    let t = Instant::now();
    while e.memory_budget().used() != 0 && t.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(e.memory_budget().used(), 0);
}

// ---------- propiedades ----------

proptest::proptest! {
    #![proptest_config(proptest::prelude::ProptestConfig::with_cases(48))]

    /// Con cualquier tamaño de ráster y de bloque (incluidos bloques de 1
    /// píxel y mayores que el ráster), cualquier número de hilos y cualquier
    /// presupuesto en que quepa un bloque: resultado idéntico, pico reservado
    /// ≤ límite y ninguna reserva sin liberar.
    #[test]
    fn any_grid_threads_and_budget_give_identical_results(
        w in 1usize..90,
        h in 1usize..90,
        bw in 1usize..100,
        bh in 1usize..100,
        threads in 1usize..6,
        extra_blocks in 0u64..4,
    ) {
        let block_px = (bw.min(w) * bh.min(h)) as u64;
        let limit = block_cost(block_px) * (1 + extra_blocks);
        let e = engine_with_memory(threads, limit);
        let (sk, st) = sink(w, h, bw, bh);
        let job = MapJob::new(
            vec![source(w, h, Behaviour::default())],
            affine_map(Duration::ZERO, None),
            sk,
        )
        .unwrap();
        e.run(job, RunOptions::default()).unwrap();
        proptest::prop_assert_eq!(st.lock().unwrap().out.clone().unwrap(), expected(w, h));
        proptest::prop_assert!(e.memory_budget().peak() <= limit);
        proptest::prop_assert_eq!(e.memory_budget().used(), 0);
    }
}

#[test]
fn disk_full_during_write_is_a_clear_error_and_releases_everything() {
    let e = engine(4);
    let (sk, st) = sink_disk_full_at(120, 120, 20, 20, 17);
    let job = MapJob::new(
        vec![source(120, 120, Behaviour::default())],
        affine_map(Duration::ZERO, None),
        sk,
    )
    .unwrap();
    let err = e.run(job, RunOptions::default()).unwrap_err();
    assert!(matches!(err, FloRastError::Io { .. }), "{err}");
    let s = st.lock().unwrap();
    assert!(!s.committed && s.dropped_uncommitted);
    assert_eq!(s.writes, 17);
    drop(s);
    let t = Instant::now();
    while e.memory_budget().used() != 0 && t.elapsed() < Duration::from_secs(2) {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(e.memory_budget().used(), 0);
}
