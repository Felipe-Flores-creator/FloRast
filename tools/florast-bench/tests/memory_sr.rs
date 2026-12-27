// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Memoria real (asignador instrumentado) de la superresolución: no pasa del
//! presupuesto más el margen documentado, y no crece con la imagen.
//!
//! Una sola prueba en este binario: el asignador cuenta todos los hilos.

#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::sync::Arc;

use florast_bench::alloc::CountingAlloc;
use florast_core::*;
use florast_io::{CogOptions, CogWriter};
use florast_sr::{Files, Origin, Request, SpectralIndex, Target, band_name};
use ndarray::Array3;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc::new();

const MARGIN: u64 = 4 << 20;
const MIB: f64 = 1048576.0;

/// Banda u16 de `n × n`, con un triángulo sin dato (obliga a rellenar), en
/// teselas de 1024 como las de Sentinel-2.
fn image(path: &Path, n: usize, px: f64, seed: usize) {
    let t = Affine::north_up(300_000.0, 6_200_000.0, px, px);
    let mut spec = RasterSpec::new(n, n, 1, DType::U16, t, Crs::Epsg(32719))
        .unwrap()
        .with_nodata(Some(0.0));
    spec.scale_offset = vec![ScaleOffset {
        scale: 1e-4,
        offset: -0.1,
    }];
    let cog = CogOptions {
        tile_size: 1024,
        ..Default::default()
    };
    let mut w = CogWriter::create(path, spec, cog).unwrap();
    let enc = w.encoder();
    for (i, win) in w.grid().iter().enumerate() {
        let data = BlockData::U16(Array3::from_shape_fn(
            (1, win.height, win.width),
            |(_, r, c)| {
                let (r, c) = (win.row + r, win.col + c);
                if r + c < n / 2 {
                    return 0;
                }
                (1500 + (r + seed).wrapping_mul(40503 * (c + 7)) % 3000) as u16
            },
        ));
        let b = enc.encode(&Block { window: win, data }, &CancelToken::new());
        w.write(i, b.unwrap()).unwrap();
    }
    Box::new(w).commit().unwrap();
}

#[test]
fn heap_stays_within_budget() {
    let dir = std::env::temp_dir().join(format!("florast-memsr-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let names = [
        "B02", "B03", "B04", "B08", "B05", "B06", "B07", "B8A", "B11", "B12",
    ];
    let all = SpectralIndex::ALL.to_vec();
    let ndvi = vec![SpectralIndex::Ndvi];
    // (producto, lado en píxeles de 10 m, MiB, hilos, índices)
    for (target, n, mib, threads, indices) in [
        (Target::M2_5, 512, 128, 4, vec![]),
        (Target::M2_5, 2048, 128, 4, vec![]),
        (Target::M2_5, 2048, 512, 8, vec![]),
        (Target::M10, 1024, 256, 4, vec![]),
        (Target::M10, 4096, 256, 4, vec![]),
        (Target::M10, 4096, 512, 8, vec![]),
        (Target::M2_5, 2048, 128, 4, ndvi.clone()),
        (Target::M5, 2048, 128, 4, ndvi),
        (Target::M5, 2048, 256, 4, vec![]),
        (Target::M10, 2048, 256, 4, all.clone()),
        (Target::M5, 2048, 256, 4, all),
    ] {
        let mut files = Files::new();
        for (i, name) in names.iter().enumerate() {
            let (px, side) = if i < 4 { (10.0, n) } else { (20.0, n / 2) };
            let p = dir.join(format!("{name}.tif"));
            image(&p, side, px, i);
            files.insert(
                band_name(name).unwrap(),
                (p.to_string_lossy().into_owned(), 1),
            );
        }
        let mut q = Request::new(Origin::Files(files), dir.join("out.tif"), target);
        q.indices = indices.clone();
        let out_mib = match target {
            Target::M2_5 if !indices.is_empty() => (n * n * 16 * indices.len() * 4) as f64 / MIB,
            Target::M5 if !indices.is_empty() => (n * n * 4 * indices.len() * 4) as f64 / MIB,
            Target::M10 if !indices.is_empty() => (n * n * indices.len() * 4) as f64 / MIB,
            Target::M2_5 => (n * n * 16 * 4 * 2) as f64 / MIB,
            Target::M5 => (n * n * 4 * 10 * 2) as f64 / MIB,
            Target::M10 => (n * n * 10 * 2) as f64 / MIB,
        };
        let limit = mib << 20;
        let (before, _) = ALLOC.sample(true);
        let e = Engine::new(EngineOptions {
            memory: MemoryLimit::Bytes(limit),
            compute_threads: Some(threads),
            ..Default::default()
        })
        .unwrap();
        let t = std::time::Instant::now();
        let rep = Arc::default();
        e.spawn_prepared(
            Box::new(move |p| florast_sr::prepare(&q, p, &rep)),
            RunOptions::default(),
        )
        .unwrap()
        .wait()
        .unwrap();
        let used = ALLOC.sample(false).1 - before;
        let s = e.tile_cache().stats();
        eprintln!(
            "{target:?} {n}², {} índices ({threads} hilos): salida {out_mib:.0} MiB, presupuesto {mib} MiB, \
             reservado {:.1} MiB, heap +{:.1} MiB, {:.1} s, {:.2} lecturas por tesela",
            indices.len(),
            e.memory_budget().peak() as f64 / MIB,
            used as f64 / MIB,
            t.elapsed().as_secs_f64(),
            s.loads as f64 / s.distinct.max(1) as f64
        );
        assert!(e.memory_budget().peak() <= limit);
        assert!(used <= limit + MARGIN, "heap +{used} > {limit}");
    }
    let _ = std::fs::remove_dir_all(dir);
}
