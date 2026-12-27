// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Mosaico de archivos: valores, sin dato, reglas, CRS, errores y limpieza.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use florast_core::*;
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};
use florast_warp::{MosaicReport, MosaicRequest, Rule};
use ndarray::Array3;

struct Tmp(PathBuf);
impl Tmp {
    fn new(n: &str) -> Self {
        let p = std::env::temp_dir().join(format!("florast-merge-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
    fn path(&self, n: &str) -> String {
        self.0.join(n).to_string_lossy().into_owned()
    }
}
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const X0: f64 = 300_000.0;
const Y0: f64 = 6_200_000.0;

/// Escribe un GeoTIFF de 10 m con origen en la celda (col, fila).
fn write(path: &str, at: (i32, i32), data: BlockData, nodata: Option<f64>, so: ScaleOffset) {
    let (bands, h, w) = data.dim();
    let t = Affine::north_up(
        X0 + 10.0 * f64::from(at.0),
        Y0 - 10.0 * f64::from(at.1),
        10.0,
        10.0,
    );
    let mut spec = RasterSpec::new(w, h, bands, data.dtype(), t, Crs::Epsg(32719))
        .unwrap()
        .with_nodata(nodata);
    spec.scale_offset = vec![so; bands];
    let mut sink = CogWriter::create(
        path,
        spec,
        CogOptions {
            tile_size: 512,
            ..Default::default()
        },
    )
    .unwrap();
    let window = Window::new(0, 0, w, h);
    let b = sink
        .encoder()
        .encode(&Block { window, data }, &CancelToken::new())
        .unwrap();
    sink.write(0, b).unwrap();
    Box::new(sink).commit().unwrap();
}

fn u8s(b: usize, h: usize, w: usize, f: impl Fn(usize, usize, usize) -> u8) -> BlockData {
    BlockData::U8(Array3::from_shape_fn((b, h, w), |(b, r, c)| f(b, r, c)))
}

fn run(req: &MosaicRequest) -> (Result<()>, MosaicReport) {
    let e = Engine::new(EngineOptions {
        memory: MemoryLimit::Bytes(32 << 20),
        ..Default::default()
    })
    .unwrap();
    let rep = Arc::new(Mutex::new(MosaicReport::default()));
    let (r2, req) = (Arc::clone(&rep), req.clone());
    let r = e
        .spawn_prepared(
            Box::new(move |p| florast_warp::merge::prepare(&req, p, &r2)),
            RunOptions::default(),
        )
        .unwrap()
        .wait()
        .map(|_| ());
    e.tile_cache().clear();
    assert_eq!(e.memory_budget().used(), 0, "quedó memoria reservada");
    let rep = std::mem::take(&mut *rep.lock().unwrap());
    (r, rep)
}

fn read(path: &str) -> (RasterSpec, Vec<Vec<f64>>) {
    tokio::runtime::Runtime::new().unwrap().block_on(async {
        let s = CogSource::open(path, &StoreOptions::default())
            .await
            .unwrap();
        let sp = s.spec().clone();
        let b = s
            .read_window(Window::new(0, 0, sp.width, sp.height))
            .await
            .unwrap();
        let v = (0..sp.bands)
            .map(|k| b.band_to_f64(k).unwrap().iter().copied().collect())
            .collect();
        (sp, v)
    })
}

fn req(d: &Tmp, files: &[&str]) -> MosaicRequest {
    let mut r = MosaicRequest::new(files.iter().map(|f| d.path(f)).collect(), d.path("out.tif"));
    r.cog.tile_size = 32;
    r
}

const ONE: ScaleOffset = ScaleOffset {
    scale: 1.0,
    offset: 0.0,
};

/// Tres imágenes u8 con sin dato distintos (255, ninguno, 0): cada regla
/// contra un cálculo directo, incluidos los huecos.
#[test]
fn rules_and_mixed_nodata_match_direct_computation() {
    let d = Tmp::new("rules");
    let v = |k: usize, r: usize, c: usize| (10 + (r * 31 + c * 17 + k * 71) % 200) as u8;
    let hole = |r: usize, c: usize| (r / 5 + c / 7).is_multiple_of(3);
    let at = [(0, 0), (40, 25), (70, -10)];
    let nd = [Some(255.0), None, Some(0.0)];
    for k in 0..3 {
        let data = u8s(1, 80, 90, |_, r, c| match nd[k] {
            Some(n) if hole(r, c) => n as u8,
            _ => v(k, r, c),
        });
        write(&d.path(&format!("{k}.tif")), at[k], data, nd[k], ONE);
    }
    for rule in [Rule::First, Rule::Min, Rule::Max] {
        let mut q = req(&d, &["0.tif", "1.tif", "2.tif"]);
        q.rule = rule;
        let (r, rep) = run(&q);
        r.unwrap();
        assert_eq!((rep.inputs, rep.used, rep.epsg), (3, 3, Some(32719)));
        let (sp, got) = read(&d.path("out.tif"));
        // Unión: columnas 0–160, filas −10–105; sin dato, el primero declarado.
        assert_eq!((sp.width, sp.height, sp.nodata), (160, 115, Some(255.0)));
        assert_eq!((sp.transform.0[0], sp.transform.0[3]), (X0, Y0 + 100.0));
        for row in 0..sp.height {
            for col in 0..sp.width {
                let vals: Vec<f64> = (0..3)
                    .filter_map(|k| {
                        let r = row as i32 - 10 - at[k].1;
                        let c = col as i32 - at[k].0;
                        if !(0..80).contains(&r) || !(0..90).contains(&c) {
                            return None;
                        }
                        let (r, c) = (r as usize, c as usize);
                        (nd[k].is_none() || !hole(r, c)).then(|| f64::from(v(k, r, c)))
                    })
                    .collect();
                let want = match rule {
                    Rule::First => vals.first().copied(),
                    Rule::Min => vals.iter().copied().reduce(f64::min),
                    Rule::Max => vals.iter().copied().reduce(f64::max),
                };
                assert_eq!(
                    got[0][row * sp.width + col],
                    want.unwrap_or(255.0),
                    "{rule:?} {row} {col}"
                );
            }
        }
    }
}

/// Un píxel RGB con una banda en 0 no toma esa banda de la otra imagen, y la
/// imagen sin nodata no tapa a la vecina fuera de su extensión.
#[test]
fn rgb_pixels_are_never_mixed() {
    let d = Tmp::new("rgb");
    write(
        &d.path("a.tif"),
        (0, 0),
        u8s(3, 40, 40, |b, _, _| [0, 50, 30][b]),
        Some(0.0),
        ONE,
    );
    write(
        &d.path("b.tif"),
        (20, 0),
        u8s(3, 40, 40, |b, _, _| [0, 120, 130][b]),
        None,
        ONE,
    );
    run(&req(&d, &["a.tif", "b.tif"])).0.unwrap();
    let (sp, g) = read(&d.path("out.tif"));
    assert_eq!((sp.width, sp.height, sp.bands), (60, 40, 3));
    let px = |c: usize| [g[0][c], g[1][c], g[2][c]];
    assert_eq!(px(30), [0.0, 50.0, 30.0]);
    // Un 0 válido (archivo sin nodata) pasa a 1: 0 es el sin dato de la salida.
    assert_eq!(px(50), [1.0, 120.0, 130.0]);
}

#[test]
fn float_scale_bbox_and_resolution() {
    let d = Tmp::new("float");
    let so = ScaleOffset {
        scale: 0.1,
        offset: -5.0,
    };
    let f = |v: f32| BlockData::F32(Array3::from_elem((1, 50, 50), v));
    write(&d.path("a.tif"), (0, 0), f(1.5), Some(-9999.0), so);
    write(&d.path("b.tif"), (60, 0), f(2.5), None, so);
    run(&req(&d, &["a.tif", "b.tif"])).0.unwrap();
    let (sp, g) = read(&d.path("out.tif"));
    assert_eq!((sp.width, sp.nodata), (110, Some(-9999.0)));
    assert_eq!(sp.scale_offset, vec![so], "la escala se conserva");
    assert_eq!((g[0][10], g[0][55], g[0][70]), (1.5, -9999.0, 2.5));
    // Otra resolución y otro CRS.
    let mut q = req(&d, &["a.tif", "b.tif"]);
    q.resolution = Some(20.0);
    q.epsg = Some(32718);
    let (r, rep) = run(&q);
    r.unwrap();
    assert_eq!((rep.pixel, rep.epsg), ((20.0, 20.0), Some(32718)));
    let (_, g) = read(&d.path("out.tif"));
    assert!(g[0].contains(&1.5) && g[0].contains(&2.5));
    // Región que no toca nada.
    q.bbox = Some([10.0, 10.0, 10.01, 10.01]);
    assert!(matches!(run(&q).0, Err(FloRastError::InvalidInput(_))));
}

#[test]
fn incompatible_inputs_are_clear_errors() {
    let d = Tmp::new("bad");
    let one = |v| u8s(1, 8, 8, move |_, _, _| v);
    write(&d.path("a.tif"), (0, 0), one(1), None, ONE);
    write(
        &d.path("rgb.tif"),
        (0, 0),
        u8s(3, 8, 8, |_, _, _| 1),
        None,
        ONE,
    );
    let half = ScaleOffset {
        scale: 0.5,
        offset: 0.0,
    };
    write(&d.path("s.tif"), (0, 0), one(1), None, half);
    let bad = |q: &MosaicRequest, word: &str| {
        let e = run(q).0.unwrap_err();
        assert!(e.to_string().contains(word), "{e}");
        assert!(!Path::new(&d.path("out.tif")).exists());
    };
    bad(&req(&d, &["a.tif", "rgb.tif"]), "bandas");
    bad(&req(&d, &["a.tif", "s.tif"]), "escala");
    bad(&req(&d, &[]), "sin archivos");
    let mut q = req(&d, &["a.tif"]);
    q.nodata = Some(-9999.0);
    bad(&q, "no cabe");
    let mut q = req(&d, &["a.tif"]);
    q.output = d.path("a.tif").into();
    bad(&q, "entrada");
    assert!(matches!(
        run(&req(&d, &["nada.tif"])).0,
        Err(FloRastError::NotFound { .. })
    ));
    assert_eq!(std::fs::read_dir(&d.0).unwrap().count(), 3, "temporales");
}
