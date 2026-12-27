// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! LAS/LAZ → ráster: mismo resultado que un cálculo directo en memoria, con
//! cualquier límite, y limpieza tras errores y cancelación.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use florast_core::{
    BlockData, BlockSource, Engine, EngineOptions, FloRastError, MemoryLimit, Result, RunOptions,
    Window,
};
use florast_io::{CogOptions, CogSource, StoreOptions};
use florast_lidar::{LidarReport, LidarRequest, PointStat, Returns, prepare};
use las::point::{Classification, Format};
use las::{Builder, Color, Point, Transform, Vector, Writer};

struct Tmp(PathBuf);
impl Tmp {
    fn new(n: &str) -> Self {
        let p = std::env::temp_dir().join(format!("florast-lidar-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn names(&self) -> Vec<String> {
        std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Clone, Copy)]
struct P {
    x: f64,
    y: f64,
    z: f64,
    class: u8,
    rn: u8,
    nr: u8,
    withheld: bool,
}

/// `n` puntos en desorden sobre 700 × 500 m, en centímetros exactos.
fn cloud(n: usize, seed: u64) -> Vec<P> {
    let mut s = seed;
    let mut rnd = |m: u64| {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        s % m
    };
    (0..n)
        .map(|_| {
            let nr = 1 + rnd(3) as u8;
            P {
                x: 300_000.0 + rnd(70_001) as f64 / 100.0,
                y: 6_200_000.0 + rnd(50_001) as f64 / 100.0,
                z: 100.0 + rnd(5000) as f64 / 100.0,
                class: [1, 2, 5, 7, 18][rnd(5) as usize],
                rn: 1 + rnd(u64::from(nr)) as u8,
                nr,
                withheld: rnd(50) == 0,
            }
        })
        .collect()
}

fn write(path: &Path, pts: &[P], format: u8) {
    let mut b = Builder::from((1, 4));
    b.point_format = Format::new(format).unwrap();
    b.point_format.is_compressed = path.extension().is_some_and(|e| e == "laz");
    let t = |offset| Transform {
        scale: 0.01,
        offset,
    };
    b.transforms = Vector {
        x: t(300_000.0),
        y: t(6_200_000.0),
        z: t(0.0),
    };
    let mut h = b.into_header().unwrap();
    h.set_wkt_crs(
        br#"PROJCS["u",GEOGCS["g",AUTHORITY["EPSG","4326"]],AUTHORITY["EPSG","32719"]]"#.to_vec(),
    )
    .unwrap();
    let f = b_format(format);
    let mut w = Writer::from_path(path, h).unwrap();
    for p in pts {
        w.write_point(Point {
            x: p.x,
            y: p.y,
            z: p.z,
            intensity: (p.z * 10.0) as u16,
            return_number: p.rn,
            number_of_returns: p.nr,
            classification: Classification::new(p.class).unwrap(),
            is_withheld: p.withheld,
            gps_time: f.has_gps_time.then_some(1.0),
            color: f.has_color.then(Color::default),
            ..Default::default()
        })
        .unwrap();
    }
    w.close().unwrap();
}
fn b_format(f: u8) -> Format {
    Format::new(f).unwrap()
}

fn engine(mib: u64) -> Engine {
    Engine::new(EngineOptions {
        memory: MemoryLimit::Bytes(mib << 20),
        ..Default::default()
    })
    .unwrap()
}

fn run(e: &Engine, req: &LidarRequest) -> (Result<()>, LidarReport) {
    let rep = Arc::new(Mutex::new(LidarReport::default()));
    let (r2, req) = (Arc::clone(&rep), req.clone());
    let r = e
        .spawn_prepared(
            Box::new(move |p| prepare(&req, p, &r2)),
            RunOptions::default(),
        )
        .unwrap()
        .wait()
        .map(|_| ());
    let rep = rep.lock().unwrap().clone();
    (r, rep)
}

fn read(path: &Path) -> (florast_core::RasterSpec, Vec<f64>) {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let s = CogSource::open(path.to_str().unwrap(), &StoreOptions::default())
            .await
            .unwrap();
        let sp = s.spec().clone();
        let b: BlockData = s
            .read_window(Window::new(0, 0, sp.width, sp.height))
            .await
            .unwrap();
        let v = b.band_to_f64(0).unwrap().iter().copied().collect();
        (sp, v)
    })
}

/// Cálculo directo, con todo en memoria.
fn naive(pts: &[P], spec: &florast_core::RasterSpec, stat: PointStat, res: f64) -> Vec<f64> {
    let t = spec.transform.0;
    let mut cells: Vec<Vec<f32>> = vec![Vec::new(); spec.width * spec.height];
    for p in pts {
        let c = ((p.x - t[0]) / res).floor() as usize;
        let r = ((t[3] - p.y) / res).floor() as usize;
        cells[r * spec.width + c].push(p.z as f32);
    }
    cells
        .iter()
        .map(|v| {
            let n = v.len() as f64;
            match stat {
                PointStat::Count => n,
                PointStat::Density => f64::from((n / (res * res)) as f32),
                _ if v.is_empty() => f64::NAN,
                PointStat::Max => v.iter().copied().fold(f32::MIN, f32::max).into(),
                PointStat::Min => v.iter().copied().fold(f32::MAX, f32::min).into(),
                PointStat::Mean => {
                    f64::from((v.iter().map(|x| f64::from(*x)).sum::<f64>() / n) as f32)
                }
            }
        })
        .collect()
}

fn same(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| x == y || (x.is_nan() && y.is_nan()))
}

#[test]
fn matches_direct_computation_at_any_memory_limit() {
    let d = Tmp::new("exact");
    let (a, b) = (cloud(120_000, 7), cloud(90_000, 99));
    let (fa, fb) = (d.0.join("a.laz"), d.0.join("b.las"));
    write(&fa, &a, 6);
    write(&fb, &b, 1);
    let all: Vec<P> = a.into_iter().chain(b).collect();
    let used: Vec<P> = all
        .iter()
        .copied()
        .filter(|p| !p.withheld && p.class != 7 && p.class != 18)
        .collect();
    for stat in [
        PointStat::Max,
        PointStat::Min,
        PointStat::Mean,
        PointStat::Count,
        PointStat::Density,
    ] {
        for (mib, tile) in [(24, 64), (256, 512)] {
            let e = engine(mib);
            let out = d.0.join("o.tif");
            let mut req = LidarRequest::new(vec![fa.clone(), fb.clone()], &out, 2.0);
            req.statistic = stat;
            req.cog = CogOptions {
                tile_size: tile,
                ..Default::default()
            };
            let (r, rep) = run(&e, &req);
            r.unwrap();
            let (spec, got) = read(&out);
            assert_eq!(rep.epsg, Some(32719));
            assert_eq!(rep.points_read, 210_000);
            assert_eq!(rep.points_used, used.len() as u64);
            assert!(
                same(&got, &naive(&used, &spec, stat, 2.0)),
                "{stat:?} {mib}"
            );
            assert_eq!(e.memory_budget().used(), 0, "quedó memoria reservada");
            assert_eq!(d.names().len(), 3, "quedaron temporales: {:?}", d.names());
        }
    }
    // Filtros: suelo y último retorno.
    let out = d.0.join("o.tif");
    let mut req = LidarRequest::new(vec![fa, fb], &out, 2.0);
    req.classes = Some(vec![2]);
    req.returns = Returns::Last;
    run(&engine(64), &req).0.unwrap();
    let want: Vec<P> = all
        .into_iter()
        .filter(|p| !p.withheld && p.class == 2 && p.rn == p.nr)
        .collect();
    let (spec, got) = read(&out);
    assert!(same(&got, &naive(&want, &spec, PointStat::Max, 2.0)));
}

#[test]
fn bad_inputs_are_clear_errors_and_leave_nothing() {
    let d = Tmp::new("bad");
    let good = d.0.join("g.laz");
    write(&good, &cloud(60_000, 3), 6);
    let bytes = std::fs::read(&good).unwrap();
    let cut = d.0.join("cut.laz");
    std::fs::write(&cut, &bytes[..bytes.len() / 2]).unwrap();
    let junk = d.0.join("junk.laz");
    std::fs::write(&junk, vec![b'x'; 5000]).unwrap();
    let out = d.0.join("o.tif");
    let e = engine(64);
    for f in [&cut, &junk] {
        let (r, _) = run(&e, &LidarRequest::new(vec![f.clone()], &out, 1.0));
        assert!(matches!(r, Err(FloRastError::CorruptFile { .. })), "{r:?}");
    }
    let mut req = LidarRequest::new(vec![good.clone()], &out, 1.0);
    req.classes = Some(vec![9]);
    let (r, _) = run(&e, &req);
    assert!(
        matches!(&r, Err(FloRastError::InvalidInput(m)) if m.contains("2: ")),
        "{r:?}"
    );
    for res in [0.0, f64::NAN, 1e-9] {
        let (r, _) = run(&e, &LidarRequest::new(vec![good.clone()], &out, res));
        assert!(
            matches!(r, Err(FloRastError::InvalidInput(_))),
            "{res}: {r:?}"
        );
    }
    let (r, _) = run(&e, &LidarRequest::new(vec![], &out, 1.0));
    assert!(matches!(r, Err(FloRastError::InvalidInput(_))));
    let (r, _) = run(&e, &LidarRequest::new(vec![d.0.join("no.laz")], &out, 1.0));
    assert!(matches!(r, Err(FloRastError::NotFound { .. })), "{r:?}");
    // Bytes alterados al azar: cualquier resultado menos un defecto interno.
    for k in 0..60usize {
        let mut b = bytes.clone();
        for j in 0..4 {
            let i = (k * 7919 + j * 104_729) % if k % 2 == 0 { 600 } else { b.len() };
            b[i] ^= (1 << (k % 8)) as u8;
        }
        let f = d.0.join("fuzz.laz");
        std::fs::write(&f, b).unwrap();
        let (r, _) = run(&e, &LidarRequest::new(vec![f.clone()], &out, 1.0));
        assert!(
            !matches!(r, Err(FloRastError::Internal { .. })),
            "{k}: {r:?}"
        );
        std::fs::remove_file(f).unwrap();
        let _ = std::fs::remove_file(&out);
    }
    assert_eq!(e.memory_budget().used(), 0);
    assert_eq!(d.names().len(), 3, "{:?}", d.names());
}

#[test]
fn cancel_frees_memory_and_temporaries() {
    let d = Tmp::new("cancel");
    let f = d.0.join("a.laz");
    write(&f, &cloud(400_000, 5), 6);
    let e = engine(64);
    for ms in [0, 5, 20, 60, 120, 250] {
        let req = LidarRequest::new(vec![f.clone(); 4], d.0.join("o.tif"), 0.5);
        let rep = Arc::default();
        let j = e
            .spawn_prepared(
                Box::new(move |p| prepare(&req, p, &rep)),
                RunOptions::default(),
            )
            .unwrap();
        std::thread::sleep(Duration::from_millis(ms));
        j.cancel();
        let t = std::time::Instant::now();
        let stage = j.progress().stage;
        let r = j.wait();
        let lat = t.elapsed();
        eprintln!(
            "cancelado a los {ms} ms en '{stage}': {lat:?} ({})",
            r.is_err()
        );
        assert!(lat < Duration::from_secs(1));
        if r.is_err() {
            assert_eq!(d.names(), ["a.laz"]);
        }
        let _ = std::fs::remove_file(d.0.join("o.tif"));
        assert_eq!(e.memory_budget().used(), 0);
    }
}
