// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Memoria real (asignador instrumentado) del mosaico de archivos y de
//! LAS/LAZ → ráster: no pasa del presupuesto más el margen documentado, y no
//! crece con el número de archivos ni de puntos.
//!
//! Una sola prueba en este binario: el asignador cuenta todos los hilos.

#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use florast_bench::alloc::CountingAlloc;
use florast_core::*;
use florast_io::{CogOptions, CogWriter};
use florast_lidar::{LidarRequest, PointStat};
use florast_warp::MosaicRequest;
use ndarray::Array3;

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc::new();

const MARGIN: u64 = 4 << 20;
const MIB: f64 = 1048576.0;

/// Corre un trabajo y devuelve el pico de heap que agregó.
fn measure(name: &str, limit: u64, data: u64, prepare: PrepareFn) {
    let (before, _) = ALLOC.sample(true);
    let e = Engine::new(EngineOptions {
        memory: MemoryLimit::Bytes(limit),
        compute_threads: Some(4),
        ..Default::default()
    })
    .unwrap();
    let t = std::time::Instant::now();
    e.spawn_prepared(prepare, RunOptions::default())
        .unwrap()
        .wait()
        .unwrap();
    let used = ALLOC.sample(false).1 - before;
    eprintln!(
        "{name}: datos {:.0} MiB, presupuesto {:.0} MiB, reservado {:.1} MiB, heap +{:.1} MiB, {:.1} s",
        data as f64 / MIB,
        limit as f64 / MIB,
        e.memory_budget().peak() as f64 / MIB,
        used as f64 / MIB,
        t.elapsed().as_secs_f64()
    );
    assert!(e.memory_budget().peak() <= limit);
    assert!(used <= limit + MARGIN, "{name}: heap +{used} > {limit}");
}

/// Imagen u16 de `n × n` con ruido, escrita por bloques.
fn image(path: &Path, n: usize, x: f64, seed: usize) {
    let spec = RasterSpec::new(
        n,
        n,
        1,
        DType::U16,
        Affine::north_up(300_000.0 + x, 6_200_000.0, 10.0, 10.0),
        Crs::Epsg(32719),
    )
    .unwrap()
    .with_nodata(Some(0.0));
    let cog = CogOptions {
        tile_size: 256,
        ..Default::default()
    };
    let mut w = CogWriter::create(path, spec, cog).unwrap();
    let enc = w.encoder();
    for (i, win) in w.grid().iter().enumerate() {
        let data = BlockData::U16(Array3::from_shape_fn(
            (1, win.height, win.width),
            |(_, r, c)| {
                (1 + (win.row + r + seed).wrapping_mul(40503 * (win.col + c + 7)) % 9999) as u16
            },
        ));
        let b = enc.encode(&Block { window: win, data }, &CancelToken::new());
        w.write(i, b.unwrap()).unwrap();
    }
    Box::new(w).commit().unwrap();
}

/// Nube LAZ (formato 6) de `n` puntos desordenados en 2 × 2 km.
fn cloud(path: &Path, n: u64) {
    let mut b = las::Builder::from((1, 4));
    b.point_format = las::point::Format::new(6).unwrap();
    b.point_format.is_compressed = true;
    let mut w = las::Writer::from_path(path, b.into_header().unwrap()).unwrap();
    let mut s = 88172645463325252u64;
    for _ in 0..n {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let p = las::Point {
            x: (s % 2_000_000) as f64 / 1000.0,
            y: ((s >> 24) % 2_000_000) as f64 / 1000.0,
            z: ((s >> 48) % 500) as f64 / 10.0,
            return_number: 1,
            number_of_returns: 1,
            gps_time: Some(0.0),
            ..Default::default()
        };
        w.write_point(p).unwrap();
    }
    w.close().unwrap();
}

#[test]
fn heap_stays_within_budget() {
    let dir = std::env::temp_dir().join(format!("florast-memml-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("out.tif");

    // 12 imágenes de 1536² muy traslapadas: 54 MiB de datos en 8 MiB.
    let n = 1536;
    let files: Vec<PathBuf> = (0..12).map(|i| dir.join(format!("{i}.tif"))).collect();
    for (i, f) in files.iter().enumerate() {
        image(f, n, 10.0 * 200.0 * i as f64, i);
    }
    for (name, count, epsg) in [
        ("mosaico de 3", 3, None),
        ("mosaico de 12", 12, None),
        ("mosaico de 1, reproyectado", 1, Some(32718)),
        ("mosaico de 3, reproyectado", 3, Some(32718)),
        ("mosaico de 12, reproyectado", 12, Some(32718)),
    ] {
        let inputs = files[..count]
            .iter()
            .map(|f| f.to_string_lossy().into_owned())
            .collect();
        let mut q = MosaicRequest::new(inputs, &out);
        q.cog.tile_size = 256;
        q.epsg = epsg;
        let rep = Arc::default();
        measure(
            name,
            8 << 20,
            (count * n * n * 2) as u64,
            Box::new(move |p| florast_warp::merge::prepare(&q, p, &rep)),
        );
    }

    for points in [500_000u64, 4_000_000] {
        let f = dir.join("nube.laz");
        cloud(&f, points);
        let mut q = LidarRequest::new(vec![f], &out, 0.5);
        q.statistic = PointStat::Mean;
        q.cog.tile_size = 256;
        let rep = Arc::default();
        measure(
            &format!("lidar, {points} puntos"),
            16 << 20,
            points * 30,
            Box::new(move |p| florast_lidar::prepare(&q, p, &rep)),
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}
