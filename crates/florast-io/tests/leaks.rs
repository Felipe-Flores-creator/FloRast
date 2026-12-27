// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Fugas de descriptores y de memoria reservada tras cientos de
//! cancelaciones (prueba 6): handles del proceso (Windows) o descriptores
//! abiertos (Linux) antes y después, con el motor en reposo.
//!
//! Una sola prueba en este binario: cuenta los descriptores de todo el proceso.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::*;
use florast_core::*;
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};

fn open_handles() -> usize {
    let pid = sysinfo::get_current_pid().unwrap();
    let mut sys = sysinfo::System::new().unwrap();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    sys.process(pid).and_then(|p| p.open_files()).unwrap()
}

/// Espera a que los hilos de E/S ociosos terminen (tokio los suelta a los 10 s).
fn settle() -> usize {
    std::thread::sleep(Duration::from_secs(11));
    open_handles()
}

#[test]
fn no_descriptor_or_reservation_leaks_after_hundreds_of_cancellations() {
    let dir = TempDir::new("leaks");
    let e = Engine::new(EngineOptions {
        compute_threads: Some(4),
        memory: MemoryLimit::Bytes(64 << 20),
        ..Default::default()
    })
    .unwrap();
    let src_path = dir.0.join("src.tif");
    write_noise(&e, &src_path, 1024, 1024, 2, 256);
    let mut rng = Lcg(11);
    let cycle = |i: usize, rng: &mut Lcg| -> bool {
        let src = e
            .io_handle()
            .block_on(CogSource::open(
                src_path.to_str().unwrap(),
                &StoreOptions::default(),
            ))
            .unwrap();
        let out = dir.0.join(format!("out_{}.tif", i % 3));
        let sink = CogWriter::create(
            &out,
            src.spec().clone(),
            CogOptions {
                tile_size: 128,
                ..Default::default()
            },
        )
        .unwrap();
        let job = MapJob::new(
            vec![Arc::new(src)],
            identity(Duration::from_micros(300)),
            Box::new(sink),
        )
        .unwrap();
        let h = e.spawn(job, RunOptions::default()).unwrap();
        std::thread::sleep(Duration::from_millis(rng.next(60)));
        let t = Instant::now();
        h.cancel();
        let r = h.wait();
        assert!(t.elapsed() < Duration::from_secs(1));
        matches!(r, Err(FloRastError::Cancelled))
    };
    for i in 0..20 {
        cycle(i, &mut rng);
    }
    let before = settle();
    let mut cancelled = 0;
    let runs = 300;
    for i in 0..runs {
        cancelled += usize::from(cycle(i, &mut rng));
    }
    let after = settle();
    // Antes de vaciar la caché, lo único reservado deben ser teselas
    // terminadas: una carga abandonada por una cancelación no queda retenida.
    let parked = e.memory_budget().used();
    let cached = e.tile_cache().stats().bytes;
    assert_eq!(parked, cached, "reservado {parked} B, en caché {cached} B");
    e.tile_cache().clear();
    eprintln!(
        "{cancelled}/{runs} cancelaciones efectivas; descriptores antes {before}, después {after}; memoria reservada tras vaciar la caché: {}",
        e.memory_budget().used()
    );
    assert!(cancelled > runs / 2, "pocas cancelaciones efectivas");
    // Una fuga de un descriptor por corrida daría +300.
    assert!(
        after <= before + 8,
        "descriptores: antes {before}, después {after}"
    );
    assert_eq!(e.memory_budget().used(), 0);
    assert!(
        dir.files().iter().all(|f| !f.contains("florast-tmp")),
        "{:?}",
        dir.files()
    );
}
