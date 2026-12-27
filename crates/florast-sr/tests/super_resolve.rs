// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Superresolución de archivos: coherencia con el dato original, sin dato,
//! independencia del bloque y del recorte, y errores.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use florast_core::*;
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};
use florast_sr::{Files, Origin, Report, Request, SpectralIndex, Target, band_name};
use ndarray::Array3;

struct Tmp(PathBuf);
impl Tmp {
    fn new(n: &str) -> Self {
        let p = std::env::temp_dir().join(format!("florast-sr-{}-{n}", std::process::id()));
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

const SCALE: ScaleOffset = ScaleOffset {
    scale: 1e-4,
    offset: -0.1,
};
const TEN: [&str; 4] = ["B02", "B03", "B04", "B08"];
const TWENTY: [&str; 6] = ["B05", "B06", "B07", "B8A", "B11", "B12"];

/// Parcelas con bordes y textura; 0 (sin dato) en una esquina y un hueco.
fn scene(px: usize, n: usize, band: usize, holes: bool) -> Array3<u16> {
    Array3::from_shape_fn((1, n, n), |(_, r, c)| {
        let (y, x) = (r * px / 10, c * px / 10);
        if holes && (y + x < 60 || (y / 20 == 5 && x / 20 == 7)) {
            return 0;
        }
        let field = (y / 34 * 7 + x / 26 * 13 + band * 3) % 11;
        let noise = (y * 7919 + x * 104_729 + band * 31) % 97;
        (2500 + 300 * field + noise) as u16
    })
}

fn write(path: &str, px: f64, data: Array3<u16>, so: ScaleOffset) {
    let (bands, h, w) = data.dim();
    let t = Affine::north_up(300_000.0, 6_200_000.0, px, px);
    let mut spec = RasterSpec::new(w, h, bands, DType::U16, t, Crs::Epsg(32719))
        .unwrap()
        .with_nodata(Some(0.0));
    spec.scale_offset = vec![so; bands];
    let opts = CogOptions {
        tile_size: 1024,
        ..Default::default()
    };
    let mut sink = CogWriter::create(path, spec, opts).unwrap();
    let block = Block {
        window: Window::new(0, 0, w, h),
        data: BlockData::U16(data),
    };
    let b = sink.encoder().encode(&block, &CancelToken::new()).unwrap();
    sink.write(0, b).unwrap();
    Box::new(sink).commit().unwrap();
}

/// Escribe las diez bandas (240 píxeles de 10 m) y devuelve sus rutas.
fn bands(tmp: &Tmp, holes: bool, so: ScaleOffset) -> Files {
    let mut f = Files::new();
    for (i, n) in TEN.iter().chain(&TWENTY).enumerate() {
        let (px, side) = if i < 4 { (10, 240) } else { (20, 120) };
        let p = tmp.path(&format!("{n}.tif"));
        write(&p, px as f64, scene(px, side, i, holes), so);
        f.insert(band_name(n).unwrap(), (p, 1));
    }
    f
}

fn run(req: &Request) -> (Result<()>, Report) {
    let e = Engine::new(EngineOptions {
        memory: MemoryLimit::Bytes(256 << 20),
        ..Default::default()
    })
    .unwrap();
    let rep = Arc::new(Mutex::new(Report::default()));
    let (r2, req) = (Arc::clone(&rep), req.clone());
    let r = e
        .spawn_prepared(
            Box::new(move |p| florast_sr::prepare(&req, p, &r2)),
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

fn read(path: &str) -> (Array3<u16>, RasterSpec) {
    futures::executor::block_on(async {
        let s = CogSource::open(path, &StoreOptions::default())
            .await
            .unwrap();
        let sp = s.spec().clone();
        let w = Window::new(0, 0, sp.width, sp.height);
        match s.read_window(w).await.unwrap() {
            BlockData::U16(a) => (a, sp),
            o => panic!("{:?}", o.dtype()),
        }
    })
}

/// Recorte de una banda desde (fila, columna), de (alto, ancho).
fn cut(a: &Array3<u16>, b: usize, at: (usize, usize), n: (usize, usize)) -> Vec<u16> {
    (0..n.0 * n.1)
        .map(|i| a[[b, at.0 + i / n.1, at.1 + i % n.1]])
        .collect()
}

/// El promedio de cada grupo de `f × f` es el dato original (±0,5 por
/// redondeo) y lo que no tenía dato sigue sin dato.
fn check_means(fine: &Array3<u16>, band: usize, src: &Array3<u16>, f: usize) {
    for ((_, r, c), &v) in src.indexed_iter() {
        let cell = cut(fine, band, (r * f, c * f), (f, f));
        if v == 0 {
            assert!(cell.iter().all(|x| *x == 0), "({r},{c}) debía quedar vacío");
            continue;
        }
        assert!(cell.iter().all(|x| *x != 0), "({r},{c}) perdió datos");
        let mean = cell.iter().map(|x| f64::from(*x)).sum::<f64>() / (f * f) as f64;
        assert!(
            (mean - f64::from(v)).abs() <= 0.51,
            "({r},{c}): {mean} y {v}"
        );
    }
}

#[test]
fn fine_bands_keep_the_original_means() {
    let tmp = Tmp::new("means");
    let files = bands(&tmp, true, SCALE);
    let out = tmp.path("x4.tif");
    let (r, rep) = run(&Request::new(
        Origin::Files(files.clone()),
        &out,
        Target::M2_5,
    ));
    r.unwrap();
    assert_eq!(rep.size, (960, 960));
    assert_eq!(rep.bands, ["B04", "B03", "B02", "B08"]);
    assert!(rep.warnings.is_empty(), "{:?}", rep.warnings);
    let (a, sp) = read(&out);
    assert_eq!(
        sp.transform.0,
        [300_000.0, 2.5, 0.0, 6_200_000.0, 0.0, -2.5]
    );
    assert_eq!(sp.scale_offset[0], SCALE);
    for (b, i) in [(0, 2), (1, 1), (2, 0), (3, 3)] {
        check_means(&a, b, &scene(10, 240, i, true), 4);
    }
    // Y agrega detalle: no es una simple repetición de píxeles.
    let cell = cut(&a, 0, (480, 412), (4, 4));
    assert!(cell.iter().any(|v| *v != cell[0]));

    let out = tmp.path("x2.tif");
    let (r, rep) = run(&Request::new(Origin::Files(files), &out, Target::M10));
    r.unwrap();
    assert_eq!(rep.size, (240, 240));
    let (a, sp) = read(&out);
    assert_eq!(sp.bands, 10);
    for (b, i) in [(0, 0), (1, 1), (2, 2), (6, 3)] {
        let src = scene(10, 240, i, true);
        assert_eq!(
            a.index_axis(ndarray::Axis(0), b),
            src.index_axis(ndarray::Axis(0), 0),
            "las bandas de 10 m van sin cambios"
        );
    }
    for (b, i) in [(3, 4), (4, 5), (5, 6), (7, 7), (8, 8), (9, 9)] {
        check_means(&a, b, &scene(20, 120, i, true), 2);
    }
}

/// A 5 m, las diez bandas conservan el valor original y van en el mismo
/// orden que a 10 m.
#[test]
fn five_meters_keeps_the_original_means() {
    let tmp = Tmp::new("five");
    let files = bands(&tmp, true, SCALE);
    let out = tmp.path("x.tif");
    let (r, rep) = run(&Request::new(Origin::Files(files), &out, Target::M5));
    r.unwrap();
    assert_eq!((rep.size, rep.pixel), ((480, 480), 5.0));
    assert_eq!(rep.bands, Target::M10.bands());
    let (a, sp) = read(&out);
    assert_eq!(sp.scale_offset, vec![SCALE; 10]);
    for (b, i) in [(0, 0), (1, 1), (2, 2), (6, 3)] {
        check_means(&a, b, &scene(10, 240, i, true), 2);
    }
    for (b, i) in [(3, 4), (4, 5), (5, 6), (7, 7), (8, 8), (9, 9)] {
        check_means(&a, b, &scene(20, 120, i, true), 4);
    }
}

/// Mismo resultado con cualquier tamaño de bloque y recortando.
#[test]
fn result_does_not_depend_on_blocks_or_crop() {
    let tmp = Tmp::new("blocks");
    let files = bands(&tmp, true, SCALE);
    let close = |a: &Array3<u16>, b: &Array3<u16>| {
        assert_eq!(a.dim(), b.dim());
        // Un redondeo distinto en el último bit de f32 puede mover 1.
        assert!(a.iter().zip(b).all(|(x, y)| x.abs_diff(*y) <= 1));
        let same = a.iter().zip(b).filter(|(x, y)| x == y).count();
        assert!(same as f64 > 0.999 * a.len() as f64);
    };
    for (target, f) in [(Target::M2_5, 4), (Target::M5, 2), (Target::M10, 1)] {
        let mut req = Request::new(Origin::Files(files.clone()), tmp.path("a.tif"), target);
        run(&req).0.unwrap();
        let (whole, sp) = read(&tmp.path("a.tif"));
        req.output = tmp.path("b.tif").into();
        req.cog.tile_size = 80;
        run(&req).0.unwrap();
        close(&whole, &read(&tmp.path("b.tif")).0);

        req.output = tmp.path("c.tif").into();
        req.bbox = Some([-71.1671, -34.3345, -71.1580, -34.3282]);
        let (r, rep) = run(&req);
        r.unwrap();
        let (part, ps) = read(&tmp.path("c.tif"));
        assert!(
            rep.size.0 < 120 * f && rep.size.1 < 120 * f,
            "{:?}",
            rep.size
        );
        let px = sp.transform.0[1];
        let c = ((ps.transform.0[0] - sp.transform.0[0]) / px).round() as usize;
        let r = ((sp.transform.0[3] - ps.transform.0[3]) / px).round() as usize;
        let same = Array3::from_shape_fn(part.dim(), |(b, y, x)| whole[[b, r + y, c + x]]);
        close(&same, &part);
    }
}

fn read_f32(path: &str) -> (Array3<f32>, RasterSpec) {
    futures::executor::block_on(async {
        let s = CogSource::open(path, &StoreOptions::default())
            .await
            .unwrap();
        let sp = s.spec().clone();
        let w = Window::new(0, 0, sp.width, sp.height);
        match s.read_window(w).await.unwrap() {
            BlockData::F32(a) => (a, sp),
            o => panic!("{:?}", o.dtype()),
        }
    })
}

/// Cada índice es su fórmula sobre las bandas afinadas, con NaN donde no hay
/// dato, en los tres productos.
#[test]
fn indices_come_from_the_refined_bands() {
    use SpectralIndex::*;
    let tmp = Tmp::new("index");
    let files = bands(&tmp, true, SCALE);
    let fine = [Ndvi, Gndvi, Savi, Evi, Ndwi];
    for (target, list) in [
        (Target::M2_5, &fine[..]),
        (Target::M5, &SpectralIndex::ALL[..]),
        (Target::M10, &SpectralIndex::ALL[..]),
    ] {
        let mut req = Request::new(Origin::Files(files.clone()), tmp.path("b.tif"), target);
        run(&req).0.unwrap();
        let (b, bs) = read(&tmp.path("b.tif"));
        req.output = tmp.path("i.tif").into();
        req.indices = list.to_vec();
        let (r, rep) = run(&req);
        r.unwrap();
        // Solo a 10 m hay índices que no ganan nada, y se avisa.
        assert_eq!(rep.warnings.len(), usize::from(target == Target::M10));
        let names: Vec<_> = list.iter().map(|i| i.name()).collect();
        assert_eq!(rep.bands, names);
        let (a, sp) = read_f32(&tmp.path("i.tif"));
        assert_eq!(sp.transform, bs.transform);
        assert!(sp.nodata.unwrap().is_nan());
        assert_eq!(a.dim(), (list.len(), bs.height, bs.width));

        let order = target.bands();
        for ((k, r, c), &v) in a.indexed_iter() {
            let dn = |n: &str| b[[order.iter().position(|o| *o == n).unwrap(), r, c]];
            let x = |n: &str| (f64::from(dn(n)) * 1e-4 - 0.1).max(0.0);
            let nd = |p: &str, q: &str| (x(p) - x(q)) / (x(p) + x(q));
            let (used, want): (&[&str], f64) = match list[k] {
                Ndvi => (&["B08", "B04"], nd("B08", "B04")),
                Ndwi => (&["B03", "B08"], nd("B03", "B08")),
                Gndvi => (&["B08", "B03"], nd("B08", "B03")),
                Savi => (
                    &["B08", "B04"],
                    1.5 * (x("B08") - x("B04")) / (x("B08") + x("B04") + 0.5),
                ),
                Evi => (
                    &["B08", "B04", "B02"],
                    2.5 * (x("B08") - x("B04"))
                        / (x("B08") + 6.0 * x("B04") - 7.5 * x("B02") + 1.0),
                ),
                Nbr => (&["B08", "B12"], nd("B08", "B12")),
                Ndre => (&["B08", "B05"], nd("B08", "B05")),
                Ndmi => (&["B08", "B11"], nd("B08", "B11")),
                Mndwi => (&["B03", "B11"], nd("B03", "B11")),
                Ndbi => (&["B11", "B08"], nd("B11", "B08")),
            };
            // Sin dato en alguna banda, o división por cero.
            if used.iter().any(|n| dn(n) == 0) || !want.is_finite() {
                assert!(v.is_nan(), "{:?} ({r},{c}) debía quedar vacío", list[k]);
            } else {
                assert!(
                    (f64::from(v) - want).abs() < 1e-5 * want.abs().max(1.0),
                    "{:?}: {v} y {want}",
                    list[k]
                );
            }
        }
    }

    // A 5 m, un índice que solo usa bandas de 10 m no pide las de 20 m y da
    // lo mismo que junto a los demás.
    let mut req = Request::new(Origin::Files(files.clone()), tmp.path("i.tif"), Target::M5);
    req.indices = SpectralIndex::ALL.to_vec();
    run(&req).0.unwrap();
    let all = read_f32(&tmp.path("i.tif")).0;
    let mut four = files.clone();
    four.retain(|n, _| TEN.contains(n));
    req.origin = Origin::Files(four);
    req.indices = vec![Ndvi];
    run(&req).0.unwrap();
    let one = read_f32(&tmp.path("i.tif")).0;
    for ((_, r, c), v) in one.indexed_iter() {
        let w = all[[0, r, c]];
        assert!(
            (v.is_nan() && w.is_nan()) || (v - w).abs() < 1e-3,
            "{v} {w}"
        );
    }

    // A 2,5 m no hay SWIR: error claro y sin archivo.
    let mut req = Request::new(Origin::Files(files), tmp.path("no.tif"), Target::M2_5);
    req.indices = vec![Nbr];
    let e = run(&req).0.unwrap_err().to_string();
    assert!(e.contains("nbr") && e.contains("B12"), "{e}");
    assert!(!std::path::Path::new(&tmp.path("no.tif")).exists());
}

/// Un solo archivo con las cuatro bandas equivale a cuatro archivos.
#[test]
fn one_multiband_file() {
    let tmp = Tmp::new("multi");
    let files = bands(&tmp, false, SCALE);
    run(&Request::new(
        Origin::Files(files),
        tmp.path("a.tif"),
        Target::M2_5,
    ))
    .0
    .unwrap();
    let each: Vec<_> = (0..4).map(|b| scene(10, 240, b, false)).collect();
    let all = Array3::from_shape_fn((4, 240, 240), |(b, r, c)| each[b][[0, r, c]]);
    let p = tmp.path("todas.tif");
    write(&p, 10.0, all, SCALE);
    let files = [("B02", 1), ("B03", 2), ("B04", 3), ("B08", 4)]
        .map(|(n, b)| (n, (p.clone(), b)))
        .into();
    run(&Request::new(
        Origin::Files(files),
        tmp.path("b.tif"),
        Target::M2_5,
    ))
    .0
    .unwrap();
    assert_eq!(read(&tmp.path("a.tif")).0, read(&tmp.path("b.tif")).0);
}

#[test]
fn clear_errors_and_warnings() {
    let tmp = Tmp::new("errors");
    let files = bands(&tmp, false, ScaleOffset::default());
    let out = tmp.path("o.tif");
    let fail = |files: Files, target, word: &str| {
        let e = run(&Request::new(Origin::Files(files), &out, target)).0;
        let e = e.unwrap_err().to_string();
        assert!(e.contains(word), "{e}");
    };
    let mut f = files.clone();
    f.remove("B8A");
    fail(f, Target::M10, "B8A");
    let mut f = files.clone();
    f.insert("B08", files["B05"].clone());
    fail(f, Target::M2_5, "no coincide");
    let f: Files = ["B02", "B03", "B04", "B08"]
        .map(|n| (n, files["B05"].clone()))
        .into();
    fail(f, Target::M2_5, "10 m");
    let mut f = files.clone();
    f.insert("B02", (files["B02"].0.clone(), 2));
    fail(f, Target::M2_5, "no existe la 2");
    assert!(!std::path::Path::new(&out).exists());

    // La salida no puede pisar una entrada.
    let me = files["B02"].0.clone();
    let r = run(&Request::new(
        Origin::Files(files.clone()),
        me,
        Target::M2_5,
    ))
    .0;
    assert!(r.unwrap_err().to_string().contains("entrada"));

    // Sin escala declarada: se supone la habitual y se avisa.
    let mut req = Request::new(Origin::Files(files), &out, Target::M2_5);
    let (r, rep) = run(&req);
    r.unwrap();
    assert!(rep.warnings[0].contains("escala"));
    req.scale = Some(1e-4);
    req.offset = Some(-0.1);
    let (r, rep) = run(&req);
    r.unwrap();
    assert!(rep.warnings.is_empty());
    assert_eq!(read(&out).1.scale_offset[0], SCALE);
}
