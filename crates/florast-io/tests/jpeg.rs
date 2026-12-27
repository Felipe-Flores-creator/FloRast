// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Lectura de GeoTIFF teselados con compresión JPEG (ortomosaicos de dron),
//! en RGB y en YCbCr con tablas compartidas (`JPEGTables`).
//!
//! JPEG pierde información y cada decodificador redondea distinto: no se
//! puede exigir igualdad bit a bit con GDAL (libjpeg). Las medias de
//! referencia salen de GDAL 3.9.2 leyendo los mismos archivos; FloRast
//! (`jpeg-decoder`) debe quedar a menos de 0,3 niveles (de 0 a 255). Medido:
//! 99,4 % y 88,3 % de valores idénticos, diferencia máxima 1 y 4.

use florast_core::{BlockData, BlockSource, Window};
use florast_io::{CogSource, StoreOptions};

fn fixture(name: &str) -> String {
    format!(
        "{}/../../vendor/async-tiff/fixtures/image-tiff/{name}",
        env!("CARGO_MANIFEST_DIR")
    )
}

fn band_means(path: &str) -> (usize, usize, Vec<f64>) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap_or_else(|e| unreachable!("{e}"));
    rt.block_on(async {
        let s = CogSource::open(path, &StoreOptions::default())
            .await
            .unwrap_or_else(|e| unreachable!("abrir {path}: {e}"));
        let (w, h) = (s.spec().width, s.spec().height);
        let d = s
            .read_window(Window::new(0, 0, w, h))
            .await
            .unwrap_or_else(|e| unreachable!("leer {path}: {e}"));
        let BlockData::U8(a) = d else {
            unreachable!("se esperaba u8")
        };
        let means = a
            .outer_iter()
            .map(|b| b.iter().map(|&v| f64::from(v)).sum::<f64>() / (w * h) as f64)
            .collect();
        (w, h, means)
    })
}

#[test]
fn jpeg_rgb_matches_gdal_within_rounding() {
    let (w, h, m) = band_means(&fixture("tiled-jpeg-rgb-u8.tif"));
    assert_eq!((w, h), (374, 499));
    for (got, want) in m.iter().zip([82.565, 69.656, 59.472]) {
        assert!(
            (got - want).abs() < 0.3,
            "media {got} frente a {want} de GDAL"
        );
    }
}

#[test]
fn jpeg_with_shared_tables_matches_gdal_within_rounding() {
    let (w, h, m) = band_means(&fixture("quad-tile.jpg.tiff"));
    assert_eq!((w, h), (512, 384));
    for (got, want) in m.iter().zip([27.214, 37.546, 44.628]) {
        assert!(
            (got - want).abs() < 0.3,
            "media {got} frente a {want} de GDAL"
        );
    }
}

/// Cuatro bandas (RGB y alfa) y tres bandas que no son RGB, hechas con GDAL:
/// cada banda debe salir en su lugar y sin invertir.
#[test]
fn jpeg_with_alpha_or_plain_bands_matches_gdal() {
    let want = [
        [84.489, 84.489],
        [170.5, 110.5],
        [84.335, 104.334],
        [254.983, 0.017],
    ];
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap_or_else(|e| unreachable!("{e}"));
    for (name, bands) in [
        ("rgba-jpeg-tiled.tif", 4),
        ("rgba-jpeg-strips.tif", 4),
        ("bands3-jpeg-strips.tif", 3),
    ] {
        let path = format!("{}/tests/data/{name}", env!("CARGO_MANIFEST_DIR"));
        for (half, col) in [(0, 0), (1, 60)] {
            let d = rt.block_on(async {
                let s = CogSource::open(&path, &StoreOptions::default()).await?;
                s.read_window(Window::new(col, 0, 60, 90)).await
            });
            let Ok(BlockData::U8(a)) = d else {
                unreachable!("{name}: {d:?}")
            };
            assert_eq!(a.dim().0, bands);
            for (b, w) in a.outer_iter().zip(want) {
                let got = b.iter().map(|&v| f64::from(v)).sum::<f64>() / 5400.0;
                assert!((got - w[half]).abs() < 0.3, "{name}: {got} frente a {w:?}");
            }
        }
    }
}
