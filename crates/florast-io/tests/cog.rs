// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Pruebas de lectura/escritura COG: ida y vuelta, escritura atómica con
//! cancelación, errores claros y robustez ante archivos corruptos.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use florast_core::*;
use florast_io::{CogOptions, CogSource, CogWriter, Compression, StoreOptions};
use futures::future::BoxFuture;
use ndarray::Array3;

struct TempDir(PathBuf);
impl TempDir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("florast-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn files(&self) -> Vec<String> {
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

fn pattern(b: usize, r: usize, c: usize, dtype: DType) -> f64 {
    let v = ((b * 7 + r * 3 + c) % 200) as f64;
    if dtype.is_float() {
        v + 0.5
    } else if dtype.is_signed_int() {
        v - 100.0
    } else {
        v
    }
}

/// Fuente sintética: `pattern(b, r, c)`; `row_sleep` simula un cálculo lento.
struct PatternSource {
    spec: RasterSpec,
}
struct PatternFetched {
    spec: RasterSpec,
    w: Window,
}
impl Fetched for PatternFetched {
    fn decode(self: Box<Self>, _c: &CancelToken) -> Result<BlockData> {
        fn mk<T: Element>(s: &RasterSpec, w: Window) -> BlockData {
            T::wrap(Array3::from_shape_fn(
                (s.bands, w.height, w.width),
                |(b, r, c)| T::from_f64(pattern(b, w.row + r, w.col + c, s.dtype)),
            ))
        }
        let (s, w) = (&self.spec, self.w);
        Ok(match s.dtype {
            DType::U8 => mk::<u8>(s, w),
            DType::U16 => mk::<u16>(s, w),
            DType::I16 => mk::<i16>(s, w),
            DType::U32 => mk::<u32>(s, w),
            DType::I32 => mk::<i32>(s, w),
            DType::F32 => mk::<f32>(s, w),
            DType::F64 => mk::<f64>(s, w),
        })
    }
}
impl ReadPlan for PatternFetched {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: 0,
            decoded: (self.w.pixels() * self.spec.bands * self.spec.dtype.size_bytes()) as u64,
        }
    }
    fn start(self: Box<Self>, _load: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        Box::pin(async move { Ok(self as Box<dyn Fetched>) })
    }
}
impl BlockSource for PatternSource {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }
    fn plan(&self, w: Window, _ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(PatternFetched {
            spec: self.spec.clone(),
            w,
        }))
    }
}

fn identity(row_sleep: Duration) -> MapFn {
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

fn spec(w: usize, h: usize, bands: usize, dtype: DType) -> RasterSpec {
    let mut s = RasterSpec::new(
        w,
        h,
        bands,
        dtype,
        Affine::north_up(300000.0, 6200000.0, 10.0, 10.0),
        Crs::Epsg(32719),
    )
    .unwrap();
    s.nodata = Some(if dtype.is_float() { f64::NAN } else { 0.0 });
    s
}

fn engine() -> Engine {
    Engine::new(EngineOptions {
        compute_threads: Some(4),
        ..Default::default()
    })
    .unwrap()
}

fn write_pattern(e: &Engine, path: &Path, s: RasterSpec, opts: CogOptions) -> Result<JobOutput> {
    let sink = CogWriter::create(path, s.clone(), opts)?;
    let job = MapJob::new(
        vec![Arc::new(PatternSource { spec: s })],
        identity(Duration::ZERO),
        Box::new(sink),
    )?;
    e.run(job, RunOptions::default())
}

fn check_pattern(data: &BlockData, s: &RasterSpec) {
    let (bands, rows, cols) = data.dim();
    assert_eq!((bands, rows, cols), (s.bands, s.height, s.width));
    for b in 0..bands {
        let a = data.band_to_f64(b).unwrap();
        for r in 0..rows {
            for c in 0..cols {
                let want = pattern(b, r, c, s.dtype);
                assert_eq!(a[[r, c]], want, "{:?} banda {b} ({r},{c})", s.dtype);
            }
        }
    }
}

#[test]
fn roundtrip_all_dtypes_sizes_bands_and_codecs() {
    let dir = TempDir::new("roundtrip");
    let e = engine();
    let dtypes = [
        DType::U8,
        DType::U16,
        DType::I16,
        DType::U32,
        DType::I32,
        DType::F32,
        DType::F64,
    ];
    let mut n = 0;
    for dtype in dtypes {
        for &(w, h) in &[(1, 1), (37, 19), (300, 161)] {
            for bands in [1, 3] {
                for (compression, predictor, tile) in [
                    (Compression::Deflate { level: 6 }, true, 16),
                    (Compression::Deflate { level: 1 }, false, 256),
                    (Compression::None, false, 32),
                ] {
                    let s = spec(w, h, bands, dtype);
                    let p = dir.0.join(format!("rt_{n}.tif"));
                    n += 1;
                    write_pattern(
                        &e,
                        &p,
                        s.clone(),
                        CogOptions {
                            tile_size: tile,
                            compression,
                            predictor,
                        },
                    )
                    .unwrap();
                    let src = e
                        .io_handle()
                        .block_on(CogSource::open(
                            p.to_str().unwrap(),
                            &StoreOptions::default(),
                        ))
                        .unwrap();
                    assert_eq!(src.spec().dtype, dtype);
                    assert_eq!(src.spec().bands, bands);
                    assert_eq!(src.spec().crs, Crs::Epsg(32719));
                    assert_eq!(src.spec().transform, s.transform);
                    assert_eq!(
                        src.spec().nodata.map(f64::is_nan),
                        s.nodata.map(f64::is_nan)
                    );
                    let data = e
                        .io_handle()
                        .block_on(src.read_window(Window::new(0, 0, w, h)))
                        .unwrap();
                    check_pattern(&data, &s);
                    // Subventana que cruza teselas.
                    if w > 20 && h > 10 {
                        let sub = src.with_window(Window::new(5, 3, w - 9, h - 7)).unwrap();
                        let d = e
                            .io_handle()
                            .block_on(sub.read_window(Window::new(0, 0, w - 9, h - 7)))
                            .unwrap();
                        let a = d.band_to_f64(0).unwrap();
                        assert_eq!(a[[0, 0]], pattern(0, 3, 5, dtype));
                        assert_eq!(a[[h - 8, w - 10]], pattern(0, h - 5, w - 5, dtype));
                    }
                }
            }
        }
    }
    // Solo quedan los archivos finales: ningún temporal.
    assert!(
        dir.files().iter().all(|f| f.starts_with("rt_")),
        "{:?}",
        dir.files()
    );
}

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
fn cancel_never_leaves_partial_or_temporary_files() {
    let dir = TempDir::new("cancel");
    let e = engine();
    let mut rng = Lcg(7);
    let mut worst = Duration::ZERO;
    let mut cancelled = 0;
    for i in 0..60 {
        let s = spec(512, 512, 1, DType::U16);
        let out = dir.0.join(format!("out_{i}.tif"));
        let sink = CogWriter::create(
            &out,
            s.clone(),
            CogOptions {
                tile_size: 64,
                ..Default::default()
            },
        )
        .unwrap();
        let job = MapJob::new(
            vec![Arc::new(PatternSource { spec: s })],
            identity(Duration::from_micros(200 + rng.next(800))),
            Box::new(sink),
        )
        .unwrap();
        let h = e.spawn(job, RunOptions::default()).unwrap();
        std::thread::sleep(Duration::from_millis(rng.next(150)));
        let t = Instant::now();
        h.cancel();
        let r = h.wait();
        worst = worst.max(t.elapsed());
        match r {
            Err(FloRastError::Cancelled) => {
                cancelled += 1;
                assert!(!out.exists(), "corrida {i}: quedó una salida parcial");
            }
            Ok(o) => assert_eq!(o.path, std::path::absolute(&out).unwrap()),
            Err(other) => panic!("corrida {i}: {other}"),
        }
        assert!(
            dir.files().iter().all(|f| !f.contains("florast-tmp")),
            "corrida {i}: quedó un temporal {:?}",
            dir.files()
        );
    }
    eprintln!("cancelaciones efectivas: {cancelled}/60, peor latencia: {worst:?}");
    assert!(
        cancelled > 30,
        "muy pocas cancelaciones efectivas: {cancelled}"
    );
    assert!(worst < Duration::from_secs(1));
}

#[test]
fn existing_output_is_replaced_only_on_success() {
    let dir = TempDir::new("replace");
    let e = engine();
    let out = dir.0.join("salida.tif");
    std::fs::write(&out, b"version anterior").unwrap();
    // Trabajo cancelado: el archivo anterior queda intacto.
    let s = spec(256, 256, 1, DType::U8);
    let sink = CogWriter::create(
        &out,
        s.clone(),
        CogOptions {
            tile_size: 32,
            ..Default::default()
        },
    )
    .unwrap();
    let job = MapJob::new(
        vec![Arc::new(PatternSource { spec: s.clone() })],
        identity(Duration::from_millis(2)),
        Box::new(sink),
    )
    .unwrap();
    let h = e.spawn(job, RunOptions::default()).unwrap();
    std::thread::sleep(Duration::from_millis(30));
    h.cancel();
    assert!(matches!(h.wait(), Err(FloRastError::Cancelled)));
    assert_eq!(std::fs::read(&out).unwrap(), b"version anterior");
    // Trabajo completo: se reemplaza.
    write_pattern(&e, &out, s, CogOptions::default()).unwrap();
    assert_ne!(std::fs::read(&out).unwrap(), b"version anterior");
    assert_eq!(dir.files(), vec!["salida.tif".to_string()]);
}

#[test]
fn clear_errors_for_missing_corrupt_truncated_and_unwritable() {
    let dir = TempDir::new("errors");
    let e = engine();
    let opts = StoreOptions::default();
    let open = |p: &str| e.io_handle().block_on(CogSource::open(p, &opts));

    let missing = dir.0.join("no_existe.tif");
    let err = open(missing.to_str().unwrap()).unwrap_err();
    assert!(matches!(err, FloRastError::NotFound { .. }), "{err}");

    let garbage = dir.0.join("basura.tif");
    std::fs::write(&garbage, b"esto no es un TIFF, solo texto cualquiera").unwrap();
    let err = open(garbage.to_str().unwrap()).unwrap_err();
    assert!(matches!(err, FloRastError::CorruptFile { .. }), "{err}");

    let good = dir.0.join("bueno.tif");
    write_pattern(
        &e,
        &good,
        spec(300, 200, 1, DType::U16),
        CogOptions {
            tile_size: 64,
            ..Default::default()
        },
    )
    .unwrap();
    let bytes = std::fs::read(&good).unwrap();
    let truncated = dir.0.join("truncado.tif");
    std::fs::write(&truncated, &bytes[..bytes.len() * 6 / 10]).unwrap();
    let r = open(truncated.to_str().unwrap()).and_then(|s| {
        e.io_handle()
            .block_on(s.read_window(Window::new(0, 0, 300, 200)))
    });
    let err = r.unwrap_err();
    assert!(
        matches!(
            err,
            FloRastError::CorruptFile { .. } | FloRastError::Io { .. }
        ),
        "{err}"
    );
    eprintln!("mensaje para archivo truncado: {err}");

    let bad_dir = dir.0.join("no").join("existe").join("salida.tif");
    let err =
        CogWriter::create(&bad_dir, spec(10, 10, 1, DType::U8), CogOptions::default()).unwrap_err();
    assert!(matches!(err, FloRastError::Io { .. }), "{err}");

    let err = CogWriter::create(
        dir.0.join("x.tif"),
        spec(10, 10, 1, DType::U8),
        CogOptions {
            tile_size: 100,
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, FloRastError::InvalidInput(_)), "{err}");
}

#[test]
fn unreachable_server_gives_network_error_quickly() {
    let e = engine();
    let opts = StoreOptions {
        max_retries: 1,
        retry_timeout: Duration::from_secs(3),
        ..Default::default()
    };
    let t = Instant::now();
    // Puerto 9 (discard) en localhost: conexión rechazada.
    let err = e
        .io_handle()
        .block_on(CogSource::open("http://127.0.0.1:9/x.tif", &opts))
        .unwrap_err();
    assert!(matches!(err, FloRastError::Network { .. }), "{err}");
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    eprintln!("mensaje de red: {err}");
}

/// Fuzzing de humo: muta bytes al azar de un COG válido; abrir y leer debe
/// terminar siempre con `Ok` o con un error, nunca con un panic ni un cuelgue.
#[test]
fn mutated_files_never_panic() {
    let dir = TempDir::new("fuzz");
    let e = engine();
    let good = dir.0.join("base.tif");
    let s = spec(70, 45, 2, DType::U16);
    write_pattern(
        &e,
        &good,
        s,
        CogOptions {
            tile_size: 32,
            ..Default::default()
        },
    )
    .unwrap();
    let base = std::fs::read(&good).unwrap();
    let target = dir.0.join("mutado.tif");
    let (mut errs, mut oks) = (0, 0);
    let iters: usize = std::env::var("FLORAST_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400);
    let seed: u64 = std::env::var("FLORAST_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2026);
    let mut rng = Lcg(seed);
    for i in 0..iters {
        let mut b = base.clone();
        for _ in 0..1 + rng.next(8) {
            let pos = rng.next(b.len() as u64) as usize;
            b[pos] = rng.next(256) as u8;
        }
        if i % 5 == 0 {
            b.truncate(rng.next(b.len() as u64) as usize + 1);
        }
        std::fs::write(&target, &b).unwrap();
        let p = target.to_str().unwrap().to_owned();
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            e.io_handle().block_on(async {
                let src = CogSource::open(&p, &StoreOptions::default()).await?;
                let sp = src.spec().clone();
                src.read_window(Window::new(0, 0, sp.width.min(4096), sp.height.min(4096)))
                    .await
            })
        }));
        match res {
            Ok(Ok(_)) => oks += 1,
            Ok(Err(_)) => errs += 1,
            Err(p) => panic!(
                "iteración {i}: panic con archivo mutado: {}",
                florast_core::panic::panic_message(&*p)
            ),
        }
    }
    eprintln!(
        "mutaciones (semilla {seed}): {oks} leídas, {errs} con error claro, 0 panics, 0 abortos"
    );
}

// ---------- caché de teselas y cargas compartidas (Fase 2) ----------

fn copy_cog(e: &Engine, src_path: &Path, dst_path: &Path, out_tile: usize) -> (JobOutput, u64) {
    let src = e
        .io_handle()
        .block_on(CogSource::open(
            src_path.to_str().unwrap(),
            &StoreOptions::default(),
        ))
        .unwrap();
    let stats = Arc::clone(src.io_stats());
    // Solo cuenta lo leído por el trabajo (no la cabecera leída al abrir).
    let before = stats.bytes();
    let sink = CogWriter::create(
        dst_path,
        src.spec().clone(),
        CogOptions {
            tile_size: out_tile,
            ..Default::default()
        },
    )
    .unwrap();
    let job = MapJob::new(
        vec![Arc::new(src)],
        identity(Duration::ZERO),
        Box::new(sink),
    )
    .unwrap()
    .with_scratch_per_pixel(0);
    let out = e.run(job, RunOptions::default()).unwrap();
    (out, stats.bytes() - before)
}

fn engine_mem(limit: u64, cache_fraction: f64, threads: usize) -> Engine {
    Engine::new(EngineOptions {
        compute_threads: Some(threads),
        memory: MemoryLimit::Bytes(limit),
        cache_fraction,
        ..Default::default()
    })
    .unwrap()
}

/// Grilla de salida desalineada (teselas de 48 sobre teselas de origen de
/// 256): con caché suficiente cada tesela de origen se lee una sola vez,
/// aunque los bloques que la comparten estén en vuelo a la vez; con caché
/// mínima o presupuesto justo se relee, pero el resultado es idéntico.
#[test]
fn shared_tile_loads_read_each_tile_once_and_results_are_identical() {
    let dir = TempDir::new("shared");
    let s = spec(1000, 700, 2, DType::U16);
    let src_path = dir.0.join("src.tif");
    write_pattern(
        &engine(),
        &src_path,
        s.clone(),
        CogOptions {
            tile_size: 256,
            ..Default::default()
        },
    )
    .unwrap();
    let file_len = std::fs::metadata(&src_path).unwrap().len();
    for (limit, frac, threads, expect_once) in [
        (256 << 20, 0.25, 8, true),
        (256 << 20, 0.25, 1, true),
        (256 << 20, 0.0, 8, false), // caché desactivada
        (4 << 20, 0.05, 8, false),  // presupuesto justo, caché mínima
    ] {
        let e = engine_mem(limit, frac, threads);
        let dst = dir.0.join(format!("dst_{limit}_{threads}_{frac}.tif"));
        let (_, read) = copy_cog(&e, &src_path, &dst, 48);
        if expect_once {
            assert!(
                read <= file_len,
                "límite {limit}, hilos {threads}: leídos {read} > archivo {file_len}"
            );
        }
        let out = e
            .io_handle()
            .block_on(CogSource::open(
                dst.to_str().unwrap(),
                &StoreOptions::default(),
            ))
            .unwrap();
        let data = e
            .io_handle()
            .block_on(out.read_window(Window::new(0, 0, 1000, 700)))
            .unwrap();
        check_pattern(&data, &s);
        assert!(e.memory_budget().peak() <= limit);
        eprintln!(
            "límite {} MiB, caché {frac}, hilos {threads}: leídos {:.2}× el archivo; caché {:?}",
            limit >> 20,
            read as f64 / file_len as f64,
            e.tile_cache().stats()
        );
    }
}

/// Una tesela corrupta que esperan varios bloques a la vez: todos reciben un
/// error claro, el trabajo falla sin salida parcial y no queda memoria
/// reservada; la carga fallida no se reutiliza en el trabajo siguiente.
#[test]
fn corrupt_shared_tile_fails_all_waiters_cleanly() {
    let dir = TempDir::new("shared-corrupt");
    let s = spec(512, 512, 1, DType::U16);
    let src_path = dir.0.join("src.tif");
    write_pattern(
        &engine(),
        &src_path,
        s,
        CogOptions {
            tile_size: 256,
            ..Default::default()
        },
    )
    .unwrap();
    // Corrompe los datos de la última tesela (zona final del archivo).
    let mut bytes = std::fs::read(&src_path).unwrap();
    let n = bytes.len();
    for b in &mut bytes[n - 200..n - 100] {
        *b ^= 0x5A;
    }
    std::fs::write(&src_path, &bytes).unwrap();
    let e = engine_mem(64 << 20, 0.25, 4);
    for attempt in 0..2 {
        let src = e
            .io_handle()
            .block_on(CogSource::open(
                src_path.to_str().unwrap(),
                &StoreOptions::default(),
            ))
            .unwrap();
        let dst = dir.0.join("dst.tif");
        // Teselas de salida de 32 sobre teselas de origen de 256: 64 bloques
        // esperan la misma tesela corrupta.
        let sink = CogWriter::create(
            &dst,
            src.spec().clone(),
            CogOptions {
                tile_size: 32,
                ..Default::default()
            },
        )
        .unwrap();
        let job = MapJob::new(
            vec![Arc::new(src)],
            identity(Duration::ZERO),
            Box::new(sink),
        )
        .unwrap();
        let err = e.run(job, RunOptions::default()).unwrap_err();
        assert!(
            matches!(err, FloRastError::CorruptFile { .. }),
            "intento {attempt}: {err}"
        );
        assert!(!dst.exists());
        // Fuera de la caché no queda nada reservado.
        e.tile_cache().clear();
        let t = Instant::now();
        while e.memory_budget().used() > 0 && t.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(e.memory_budget().used(), 0, "intento {attempt}");
    }
    assert!(
        dir.files().iter().all(|f| f == "src.tif"),
        "{:?}",
        dir.files()
    );
}
