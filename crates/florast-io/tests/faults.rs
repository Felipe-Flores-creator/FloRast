// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Inyección de fallos (prueba 8): HTTP truncado o colgado a mitad de una
//! respuesta, y destino sin permiso de escritura. Siempre un error claro, sin
//! salidas parciales, y la cancelación sigue respondiendo en < 1 s.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::http::{Fault, serve};
use common::*;
use florast_core::*;
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};

fn engine() -> Engine {
    Engine::new(EngineOptions {
        compute_threads: Some(4),
        memory: MemoryLimit::Bytes(256 << 20),
        ..Default::default()
    })
    .unwrap()
}

/// COG de ruido de 1024² con teselas de 256, en memoria.
fn cog_bytes(dir: &TempDir, e: &Engine) -> Vec<u8> {
    let p = dir.0.join("src.tif");
    write_noise(e, &p, 1024, 1024, 1, 256);
    std::fs::read(p).unwrap()
}

/// Rango de datos de teselas: todo lo que empieza después de la cabecera.
const TILE_ZONE: u64 = 4096;

fn copy_job(e: &Engine, src: CogSource, out: &std::path::Path) -> MapJob {
    let sink = CogWriter::create(
        out,
        src.spec().clone(),
        CogOptions {
            tile_size: 128,
            ..Default::default()
        },
    )
    .unwrap();
    let _ = e;
    MapJob::new(
        vec![Arc::new(src)],
        identity(Duration::ZERO),
        Box::new(sink),
    )
    .unwrap()
}

#[test]
fn truncated_http_response_gives_clear_network_error() {
    let dir = TempDir::new("http-trunc");
    let e = engine();
    let server = serve(cog_bytes(&dir, &e), "src.tif", Fault::Truncate, TILE_ZONE);
    let opts = StoreOptions {
        max_retries: 1,
        retry_timeout: Duration::from_secs(3),
        request_timeout: Duration::from_secs(3),
        ..Default::default()
    };
    let src = e
        .io_handle()
        .block_on(CogSource::open(&server.url, &opts))
        .unwrap();
    let stats = Arc::clone(src.io_stats());
    let out = dir.0.join("out.tif");
    let t = Instant::now();
    let err = e
        .run(copy_job(&e, src, &out), RunOptions::default())
        .unwrap_err();
    eprintln!(
        "HTTP truncado → {err} ({:?}, {} reintentos)",
        t.elapsed(),
        stats.retries()
    );
    // Se reintentó (fallo transitorio) antes de rendirse.
    assert!(stats.retries() >= 1, "sin reintentos");
    assert!(matches!(err, FloRastError::Network { .. }), "{err}");
    assert!(err.to_string().contains(&server.url), "{err}");
    assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
    assert!(!out.exists());
    assert!(
        dir.files().iter().all(|f| f == "src.tif"),
        "{:?}",
        dir.files()
    );
}

#[test]
fn stalled_http_response_times_out_and_is_cancellable() {
    let dir = TempDir::new("http-stall");
    let e = engine();
    let server = serve(cog_bytes(&dir, &e), "src.tif", Fault::Stall, TILE_ZONE);
    // 1) Sin cancelar: el tiempo de espera por petición convierte el cuelgue en error.
    let opts = StoreOptions {
        max_retries: 0,
        retry_timeout: Duration::from_secs(2),
        request_timeout: Duration::from_secs(2),
        ..Default::default()
    };
    let src = e
        .io_handle()
        .block_on(CogSource::open(&server.url, &opts))
        .unwrap();
    let out = dir.0.join("out.tif");
    let t = Instant::now();
    let err = e
        .run(copy_job(&e, src, &out), RunOptions::default())
        .unwrap_err();
    eprintln!("HTTP colgado → {err} ({:?})", t.elapsed());
    assert!(matches!(err, FloRastError::Network { .. }), "{err}");
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    assert!(!out.exists());

    // 2) Con tiempo de espera largo: cancelar durante el cuelgue responde en < 1 s.
    let opts = StoreOptions {
        request_timeout: Duration::from_secs(60),
        ..opts
    };
    let src = e
        .io_handle()
        .block_on(CogSource::open(&server.url, &opts))
        .unwrap();
    let h = e
        .spawn(copy_job(&e, src, &out), RunOptions::default())
        .unwrap();
    std::thread::sleep(Duration::from_millis(400));
    assert!(!h.is_finished());
    let t = Instant::now();
    h.cancel();
    assert!(matches!(h.wait(), Err(FloRastError::Cancelled)));
    eprintln!("cancelación durante cuelgue HTTP: {:?}", t.elapsed());
    assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    assert!(!out.exists());
}

/// Destino sin permiso de escritura: error `Io` con la ruta; el archivo
/// existente queda intacto y no quedan temporales.
#[test]
fn write_permission_denied_is_a_clear_error() {
    let dir = TempDir::new("perm");
    let e = engine();
    let src_path = dir.0.join("src.tif");
    write_noise(&e, &src_path, 256, 256, 1, 128);
    let src = e
        .io_handle()
        .block_on(CogSource::open(
            src_path.to_str().unwrap(),
            &StoreOptions::default(),
        ))
        .unwrap();
    // Windows: un destino de solo lectura no se puede reemplazar.
    // Unix: un directorio sin escritura no admite el temporal.
    #[cfg(windows)]
    let (out, guard) = {
        let out = dir.0.join("protegido.tif");
        std::fs::write(&out, b"original").unwrap();
        let mut p = std::fs::metadata(&out).unwrap().permissions();
        p.set_readonly(true);
        std::fs::set_permissions(&out, p).unwrap();
        (out.clone(), out)
    };
    #[cfg(unix)]
    let (out, guard) = {
        use std::os::unix::fs::PermissionsExt;
        let ro = dir.0.join("ro");
        std::fs::create_dir(&ro).unwrap();
        std::fs::set_permissions(&ro, std::fs::Permissions::from_mode(0o555)).unwrap();
        (ro.join("salida.tif"), ro)
    };
    let sink = CogWriter::create(&out, src.spec().clone(), CogOptions::default());
    let err = match sink {
        // Unix: falla al crear el temporal, antes de procesar.
        Err(e) => e,
        Ok(sink) => {
            let job = MapJob::new(
                vec![Arc::new(src)],
                identity(Duration::ZERO),
                Box::new(sink),
            )
            .unwrap();
            e.run(job, RunOptions::default()).unwrap_err()
        }
    };
    eprintln!("permiso denegado → {err}");
    assert!(matches!(err, FloRastError::Io { .. }), "{err}");
    // El mensaje nombra el archivo afectado.
    let name = if cfg!(windows) {
        "protegido.tif"
    } else {
        "salida.tif"
    };
    assert!(err.to_string().contains(name), "{err}");
    #[cfg(windows)]
    {
        assert_eq!(std::fs::read(&out).unwrap(), b"original");
        assert!(
            dir.files().iter().all(|f| !f.contains("florast-tmp")),
            "{:?}",
            dir.files()
        );
        let mut p = std::fs::metadata(&guard).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(&guard, p).unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&guard, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// Un corte transitorio (solo las primeras respuestas de teselas fallan) se
/// recupera con los reintentos: el trabajo termina y el resultado es correcto.
#[test]
fn transient_truncation_is_retried_and_recovers() {
    let dir = TempDir::new("http-flaky");
    let e = engine();
    let bytes = cog_bytes(&dir, &e);
    let server = common::http::serve_flaky(bytes, "src.tif", TILE_ZONE, 3);
    let opts = StoreOptions {
        max_retries: 4,
        retry_timeout: Duration::from_secs(20),
        ..Default::default()
    };
    let src = e
        .io_handle()
        .block_on(CogSource::open(&server.url, &opts))
        .unwrap();
    let stats = Arc::clone(src.io_stats());
    let out = dir.0.join("out.tif");
    e.run(copy_job(&e, src, &out), RunOptions::default())
        .unwrap();
    eprintln!(
        "cortes transitorios recuperados con {} reintentos",
        stats.retries()
    );
    assert!(stats.retries() >= 1);
    let got = e
        .io_handle()
        .block_on(CogSource::open(
            out.to_str().unwrap(),
            &StoreOptions::default(),
        ))
        .unwrap();
    let data = e
        .io_handle()
        .block_on(got.read_window(Window::new(0, 0, 1024, 1024)))
        .unwrap();
    let a = data.band_to_f64(0).unwrap();
    for (r, c) in [(0, 0), (511, 700), (1023, 1023), (300, 5)] {
        assert_eq!(a[[r, c]], f64::from(value(0, r, c)));
    }
}
