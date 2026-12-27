// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Estadísticas zonales y máscara de polígonos de punta a punta: COG
//! sintético en disco → motor con presupuesto chico → CSV, comparado contra
//! un cálculo directo píxel por píxel.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use florast_core::*;
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};
use florast_vector::zonal::{self, Zonal, ZonalReport};
use florast_vector::{Layer, PixelShapes, PolygonMask};
use futures::FutureExt;
use futures::future::BoxFuture;
use ndarray::Array3;

struct TempDir(PathBuf);
impl TempDir {
    fn new(name: &str) -> Self {
        let p = std::env::temp_dir().join(format!("florast-vec-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const W: usize = 1300;
const H: usize = 900;
const X0: f64 = 300_000.0;
const Y0: f64 = 6_200_000.0;
const RES: f64 = 10.0;

/// Valor del píxel; NaN (sin dato) en una franja diagonal.
fn value(r: usize, c: usize) -> f32 {
    if (r + 2 * c) % 97 < 3 {
        f32::NAN
    } else {
        ((r * 31 + c * 17) % 1000) as f32 * 0.01 - 3.0
    }
}

struct Pattern {
    spec: RasterSpec,
}
struct PatternFetched(Window);
impl Fetched for PatternFetched {
    fn decode(self: Box<Self>, _c: &CancelToken) -> Result<BlockData> {
        let w = self.0;
        Ok(BlockData::F32(Array3::from_shape_fn(
            (1, w.height, w.width),
            |(_, r, c)| value(w.row + r, w.col + c),
        )))
    }
}
struct PatternPlan(Window);
impl ReadPlan for PatternPlan {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: 0,
            decoded: 4 * self.0.pixels() as u64,
        }
    }
    fn start(self: Box<Self>, _l: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        futures::future::ready(Ok(Box::new(PatternFetched(self.0)) as Box<dyn Fetched>)).boxed()
    }
}
impl BlockSource for Pattern {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }
    fn plan(&self, w: Window, _c: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(PatternPlan(w)))
    }
}

fn base_spec() -> RasterSpec {
    RasterSpec::new(
        W,
        H,
        1,
        DType::F32,
        Affine::north_up(X0, Y0, RES, RES),
        Crs::Epsg(32719),
    )
    .unwrap()
    .with_nodata(Some(f64::NAN))
}

fn engine(mib: u64) -> Engine {
    Engine::new(EngineOptions {
        memory: MemoryLimit::Bytes(mib * 1024 * 1024),
        compute_threads: Some(4),
        ..Default::default()
    })
    .unwrap()
}

fn write_raster(dir: &Path) -> PathBuf {
    let path = dir.join("valores.tif");
    let spec = base_spec();
    let src: Arc<dyn BlockSource> = Arc::new(Pattern { spec: spec.clone() });
    let sink = CogWriter::create(&path, spec, CogOptions::default()).unwrap();
    let (job, _) = map_job(&[Raster::source(src, 0).unwrap()], Box::new(sink)).unwrap();
    engine(256).run(job, RunOptions::default()).unwrap();
    path
}

/// Polígonos en coordenadas UTM: un cuadrado con agujero, un triángulo que
/// cruza un borde del ráster, un multipolígono, uno fuera y uno nulo.
fn zones_utm() -> Vec<Vec<Vec<(f64, f64)>>> {
    let p = |c: f64, r: f64| (X0 + c * RES, Y0 - r * RES);
    vec![
        vec![
            vec![
                p(100.3, 100.7),
                p(700.2, 100.7),
                p(700.2, 650.1),
                p(100.3, 650.1),
            ],
            vec![
                p(300.0, 300.0),
                p(400.0, 300.0),
                p(400.0, 400.0),
                p(300.0, 400.0),
            ],
        ],
        vec![vec![p(1100.4, 500.2), p(1450.0, 880.6), p(900.9, 870.3)]],
        vec![
            vec![p(10.2, 10.2), p(60.7, 12.0), p(30.1, 70.9)],
            vec![
                p(800.5, 50.5),
                p(1000.5, 50.5),
                p(1000.5, 80.5),
                p(800.5, 80.5),
            ],
        ],
        vec![vec![
            p(-500.0, -500.0),
            p(-400.0, -500.0),
            p(-450.0, -420.0),
        ]],
        vec![],
    ]
}

fn geojson(polys: &[Vec<Vec<(f64, f64)>>], crs: Option<&str>) -> String {
    let feats: Vec<String> = polys
        .iter()
        .enumerate()
        .map(|(i, rings)| {
            let geom = if rings.is_empty() {
                "null".to_string()
            } else {
                let rs: Vec<String> = rings
                    .iter()
                    .map(|r| {
                        let mut pts: Vec<String> =
                            r.iter().map(|(x, y)| format!("[{x:.6},{y:.6}]")).collect();
                        pts.push(pts[0].clone());
                        format!("[[{}]]", pts.join(","))
                    })
                    .collect();
                format!(
                    r#"{{"type":"MultiPolygon","coordinates":[{}]}}"#,
                    rs.join(",")
                )
            };
            // Cada anillo como un polígono aparte: el agujero del primero
            // funciona igual por la regla par-impar.
            format!(
                r#"{{"type":"Feature","properties":{{"nombre":"zona, {i}","n":{i}}},"geometry":{geom}}}"#
            )
        })
        .collect();
    let crs = crs.map_or(String::new(), |c| {
        format!(r#""crs":{{"type":"name","properties":{{"name":"{c}"}}}},"#)
    });
    format!(
        r#"{{"type":"FeatureCollection",{crs}"features":[{}]}}"#,
        feats.join(",")
    )
}

/// Anillos UTM en píxeles, con la misma inversa de la georreferencia que
/// el rasterizador.
fn to_px(rings: &[Vec<(f64, f64)>]) -> Vec<Vec<(f64, f64)>> {
    let det = RES * -RES;
    rings
        .iter()
        .map(|r| {
            r.iter()
                .map(|p| ((-RES * (p.0 - X0)) / det, (RES * (p.1 - Y0)) / det))
                .collect()
        })
        .collect()
}

/// Centro del píxel `(r, c)` dentro de `px` (anillos en píxeles), con los
/// empates de `gdal_rasterize`.
fn inside(px: &[Vec<(f64, f64)>], r: usize, c: usize) -> bool {
    let (x, y) = (c as f64 + 0.5, r as f64 + 0.5);
    let mut inn = false;
    for ring in px {
        for k in 0..ring.len() {
            let (a, b) = (ring[k], ring[(k + 1) % ring.len()]);
            if (a.1 <= y && y < b.1) || (b.1 <= y && y < a.1) {
                let xi = a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1);
                if x > xi {
                    inn = !inn;
                }
            }
        }
    }
    inn
}

/// (conteo, suma, media, mín, máx, desv) por cálculo directo.
fn brute(rings: &[Vec<(f64, f64)>]) -> (u64, f64, f64, f64, f64, f64) {
    let px = to_px(rings);
    let mut v = Vec::new();
    for r in 0..H {
        for c in 0..W {
            if inside(&px, r, c) {
                let z = value(r, c) as f64;
                if !z.is_nan() {
                    v.push(z);
                }
            }
        }
    }
    let n = v.len() as f64;
    if v.is_empty() {
        return (0, f64::NAN, f64::NAN, f64::NAN, f64::NAN, f64::NAN);
    }
    let sum: f64 = v.iter().sum();
    let mean = sum / n;
    let sd = (v.iter().map(|z| (z - mean).powi(2)).sum::<f64>() / n).sqrt();
    let mn = v.iter().copied().fold(f64::INFINITY, f64::min);
    let mx = v.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    (v.len() as u64, sum, mean, mn, mx, sd)
}

fn run_zonal(e: &Engine, req: Zonal) -> (Result<JobOutput>, Arc<Mutex<ZonalReport>>) {
    let rep = Arc::new(Mutex::new(ZonalReport::default()));
    let r2 = Arc::clone(&rep);
    let h = e
        .spawn_prepared(
            Box::new(move |p| zonal::prepare(&req, p, &r2)),
            RunOptions::default(),
        )
        .unwrap();
    (h.wait(), rep)
}

fn parse_csv(path: &Path) -> Vec<Vec<String>> {
    // CSV simple: solo comillas en el atributo "nombre".
    let text = std::fs::read_to_string(path).unwrap();
    text.lines()
        .map(|l| {
            let mut out = Vec::new();
            let mut cur = String::new();
            let mut q = false;
            for ch in l.chars() {
                match ch {
                    '"' => q = !q,
                    ',' if !q => out.push(std::mem::take(&mut cur)),
                    c => cur.push(c),
                }
            }
            out.push(cur);
            out
        })
        .collect()
}

#[test]
fn zonal_matches_direct_computation_within_small_budget() {
    let dir = TempDir::new("zonal");
    let raster = write_raster(&dir.0);
    let polys = zones_utm();
    let zones = dir.0.join("zonas.geojson");
    std::fs::write(&zones, geojson(&polys, Some("urn:ogc:def:crs:EPSG::32719"))).unwrap();
    let out = dir.0.join("stats.csv");
    let e = engine(24);
    let mut req = Zonal::new(raster.to_str().unwrap(), &zones, &out);
    req.block_size = 256;
    let (r, rep) = run_zonal(&e, req);
    let o = r.unwrap();
    assert_eq!(o.path, out);
    assert!(
        e.memory_budget().peak() <= e.memory_budget().limit(),
        "pico {} > límite",
        e.memory_budget().peak()
    );
    assert_eq!(e.memory_budget().used(), e.tile_cache().stats().bytes);
    let rows = parse_csv(&out);
    assert_eq!(
        rows[0],
        [
            "fid", "nombre", "n", "_count", "_sum", "_mean", "_min", "_max", "_stdev"
        ]
    );
    assert_eq!(rows.len(), polys.len() + 1);
    for (i, rings) in polys.iter().enumerate() {
        let row = &rows[i + 1];
        assert_eq!(row[0], i.to_string());
        assert_eq!(row[1], format!("zona, {i}"));
        let (n, sum, mean, mn, mx, sd) = brute(rings);
        assert_eq!(row[3], n.to_string(), "conteo del elemento {i}");
        if n == 0 {
            assert!(row[4..].iter().all(String::is_empty), "{row:?}");
            continue;
        }
        let f = |k: usize| row[k].parse::<f64>().unwrap();
        assert!((f(4) - sum).abs() < 1e-6 * sum.abs().max(1.0), "suma {i}");
        assert!((f(5) - mean).abs() < 1e-9, "media {i}");
        assert_eq!((f(6), f(7)), (mn, mx), "mín/máx {i}");
        assert!((f(8) - sd).abs() < 1e-9, "desv {i}");
    }
    let r = rep.lock().unwrap();
    assert_eq!((r.features, r.features_inside), (5, 3));
    assert_eq!(r.warnings.len(), 1, "{:?}", r.warnings);
}

#[test]
fn zonal_from_lonlat_is_reprojected() {
    // Mismo ráster; un polígono en longitud/latitud debe dar lo mismo que su
    // versión UTM transformada con el mismo proj-core.
    let dir = TempDir::new("lonlat");
    let raster = write_raster(&dir.0);
    let t = florast_warp::CrsTransform::new(Crs::Epsg(32719), Crs::Epsg(4326)).unwrap();
    let mut ring = zones_utm()[0][0].clone();
    t.apply(&mut ring);
    let zones = dir.0.join("zonas.geojson");
    std::fs::write(&zones, geojson(&[vec![ring.clone()]], None)).unwrap();
    let out = dir.0.join("stats.csv");
    let (r, _) = run_zonal(
        &engine(64),
        Zonal::new(raster.to_str().unwrap(), &zones, &out),
    );
    r.unwrap();
    let rows = parse_csv(&out);
    // Referencia: el anillo vuelto a UTM (pérdida de 1e-6° al escribir).
    let back = florast_warp::CrsTransform::new(Crs::Epsg(4326), Crs::Epsg(32719)).unwrap();
    let parsed = Layer::read(&zones).unwrap();
    let mut utm = parsed.features[0].rings[0].clone();
    back.apply(&mut utm);
    let (n, ..) = brute(&[utm]);
    assert_eq!(rows[1][3], n.to_string());
}

#[test]
fn polygon_mask_clips_a_graph() {
    let dir = TempDir::new("mask");
    let raster = write_raster(&dir.0);
    let src = futures::executor::block_on(CogSource::open(
        raster.to_str().unwrap(),
        &StoreOptions::default(),
    ))
    .unwrap();
    let spec = src.spec().clone();
    let polys = zones_utm();
    let layer = Layer::parse(&geojson(&polys, Some("EPSG:32719"))).unwrap();
    let shapes = Arc::new(PixelShapes::new(&layer, &spec).unwrap());
    let mask: Arc<dyn BlockSource> = Arc::new(PolygonMask::new(shapes, &spec, None).unwrap());
    let v = Raster::source(Arc::new(src), 0).unwrap();
    let out = v.mask(&Raster::source(mask, 0).unwrap());
    let path = dir.0.join("recorte.tif");
    let sink = CogWriter::create(&path, spec.clone(), CogOptions::default()).unwrap();
    let (job, _) = map_job(&[out], Box::new(sink)).unwrap();
    engine(32).run(job, RunOptions::default()).unwrap();
    let back = futures::executor::block_on(async {
        let s = CogSource::open(path.to_str().unwrap(), &StoreOptions::default()).await?;
        s.read_window(Window::new(0, 0, W, H)).await
    })
    .unwrap();
    let BlockData::F32(a) = back else { panic!() };
    let pxs: Vec<_> = polys.iter().map(|p| to_px(p)).collect();
    for r in (0..H).step_by(7) {
        for c in (0..W).step_by(5) {
            let any = pxs.iter().any(|p| inside(p, r, c));
            let want = if any { value(r, c) } else { f32::NAN };
            let got = a[[0, r, c]];
            assert!(
                got == want || (got.is_nan() && want.is_nan()),
                "({r}, {c}): {got} vs {want}"
            );
        }
    }
}

#[test]
fn cancel_is_fast_and_leaves_no_output() {
    let dir = TempDir::new("cancel");
    let raster = write_raster(&dir.0);
    // Muchos polígonos chicos sobre todo el ráster.
    let mut polys = Vec::new();
    for k in 0..4000 {
        let (c, r) = ((k * 37 % W) as f64, (k * 53 % H) as f64);
        let p = |dc: f64, dr: f64| (X0 + (c + dc) * RES, Y0 - (r + dr) * RES);
        polys.push(vec![vec![p(0.0, 0.0), p(9.3, 0.4), p(4.1, 8.8)]]);
    }
    let zones = dir.0.join("zonas.geojson");
    std::fs::write(&zones, geojson(&polys, Some("EPSG:32719"))).unwrap();
    let out = dir.0.join("stats.csv");
    let e = engine(16);
    let mut req = Zonal::new(raster.to_str().unwrap(), &zones, &out);
    req.block_size = 64;
    let rep = Arc::new(Mutex::new(ZonalReport::default()));
    let r2 = Arc::clone(&rep);
    let h = e
        .spawn_prepared(
            Box::new(move |p| zonal::prepare(&req, p, &r2)),
            RunOptions::default(),
        )
        .unwrap();
    while h.progress().blocks_done == 0 && !h.is_finished() {
        std::thread::sleep(Duration::from_millis(1));
    }
    let t = Instant::now();
    h.cancel();
    let r = h.wait();
    let dt = t.elapsed();
    if r.is_ok() {
        // Terminó antes de cancelar: la prueba no aplica en este equipo.
        return;
    }
    assert!(r.unwrap_err().is_cancelled());
    assert!(dt < Duration::from_millis(500), "{dt:?}");
    assert!(!out.exists());
    let left: Vec<_> = std::fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("florast-tmp"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn vector_too_big_for_budget_is_a_clear_error() {
    let dir = TempDir::new("big");
    let raster = write_raster(&dir.0);
    let zones = dir.0.join("zonas.geojson");
    // ~6 MB de GeoJSON con un presupuesto de 16 MiB (máx. 4 MiB vectorial).
    let mut polys = Vec::new();
    for k in 0..60_000 {
        let (c, r) = ((k % W) as f64, (k % H) as f64);
        let p = |dc: f64, dr: f64| (X0 + (c + dc) * RES, Y0 - (r + dr) * RES);
        polys.push(vec![vec![p(0.0, 0.0), p(1.0, 0.0), p(0.0, 1.0)]]);
    }
    std::fs::write(&zones, geojson(&polys, Some("EPSG:32719"))).unwrap();
    let out = dir.0.join("stats.csv");
    let (r, _) = run_zonal(
        &engine(16),
        Zonal::new(raster.to_str().unwrap(), &zones, &out),
    );
    let e = r.unwrap_err();
    assert!(matches!(e, FloRastError::OutOfMemory { .. }), "{e}");
    assert!(e.to_string().contains("GeoJSON"), "{e}");
}
