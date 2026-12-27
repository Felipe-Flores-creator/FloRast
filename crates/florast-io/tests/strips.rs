// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! GeoTIFF guardados por franjas (habituales en exportaciones de programas de
//! fotogrametría): se leen igual que los teselados.

#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::io::Write;
use std::path::Path;

use common::{TempDir, value};
use florast_core::{BlockData, BlockSource, FloRastError, Result, Window};
use florast_io::{CogSource, StoreOptions};

const BANDS: usize = 3;

/// Escribe un TIFF u16 de 3 bandas con franjas de `rows` filas. La última
/// queda más corta, sin relleno. `declare` omite `RowsPerStrip` si es falso.
fn write(path: &Path, (w, h): (usize, usize), rows: usize, deflate: bool, declare: bool) {
    let strips: Vec<Vec<u8>> = (0..h)
        .step_by(rows)
        .map(|r0| {
            let mut raw = Vec::new();
            for r in r0..(r0 + rows).min(h) {
                for c in 0..w {
                    for b in 0..BANDS {
                        raw.extend_from_slice(&value(b, r, c).to_le_bytes());
                    }
                }
            }
            if !deflate {
                return raw;
            }
            let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            z.write_all(&raw).unwrap();
            z.finish().unwrap()
        })
        .collect();
    let mut out = b"II*\0\0\0\0\0".to_vec();
    let mut offsets = Vec::new();
    for s in &strips {
        offsets.push(out.len() as u32);
        out.extend_from_slice(s);
    }
    let counts: Vec<u32> = strips.iter().map(|s| s.len() as u32).collect();
    // Los valores de más de 4 bytes van antes de la IFD.
    let mut long = |v: &[u32]| -> (u32, u32) {
        if let [x] = v {
            return (1, *x);
        }
        let at = out.len() as u32;
        v.iter()
            .for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
        (v.len() as u32, at)
    };
    let (off, cnt) = (long(&offsets), long(&counts));
    let bits = out.len() as u32;
    [16u16; BANDS]
        .iter()
        .for_each(|x| out.extend_from_slice(&x.to_le_bytes()));
    let mut tags = vec![
        (256u16, 4u16, 1u32, w as u32),
        (257, 4, 1, h as u32),
        (258, 3, BANDS as u32, bits),
        (259, 3, 1, if deflate { 8 } else { 1 }),
        (262, 3, 1, 2),
        (273, 4, off.0, off.1),
        (277, 3, 1, BANDS as u32),
        (278, 4, 1, rows as u32),
        (279, 4, cnt.0, cnt.1),
    ];
    tags.retain(|t| declare || t.0 != 278);
    let ifd = out.len() as u32;
    out[4..8].copy_from_slice(&ifd.to_le_bytes());
    out.extend_from_slice(&(tags.len() as u16).to_le_bytes());
    for (tag, ty, n, v) in tags {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&ty.to_le_bytes());
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&[0; 4]);
    std::fs::write(path, out).unwrap();
}

fn read(path: &Path, w: Option<Window>) -> Result<(CogSource, BlockData)> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let s = CogSource::open(path.to_str().unwrap(), &StoreOptions::default()).await?;
        let all = Window::new(0, 0, s.spec().width, s.spec().height);
        let d = s.read_window(w.unwrap_or(all)).await?;
        Ok((s, d))
    })
}

fn check(d: &BlockData, at: Window) {
    let BlockData::U16(a) = d else {
        panic!("se esperaba u16")
    };
    assert_eq!(a.dim(), (BANDS, at.height, at.width));
    for ((b, r, c), v) in a.indexed_iter() {
        assert_eq!(*v, value(b, at.row + r, at.col + c), "({b}, {r}, {c})");
    }
}

#[test]
fn every_strip_layout_reads_exactly() {
    let dir = TempDir::new("strips");
    let p = dir.0.join("a.tif");
    let (w, h) = (97, 203);
    for deflate in [false, true] {
        // 1 fila, altura no divisible, divisible y toda la imagen en una.
        for rows in [1, 7, 64, 29, h] {
            for declare in [true, rows != h] {
                write(&p, (w, h), rows, deflate, declare);
                let (s, d) = read(&p, None).unwrap();
                check(&d, Window::new(0, 0, w, h));
                // Toca la última franja, que es más corta.
                let part = Window::new(31, 150, 40, 53);
                check(&read(&p, Some(part)).unwrap().1, part);
                // Sin comprimir no hace falta cargar la imagen entera.
                if rows == h {
                    assert_eq!(s.tile_size(), (w, if deflate { h } else { 64 }));
                }
            }
        }
    }
}

#[test]
fn damaged_strips_are_errors() {
    let dir = TempDir::new("strips-bad");
    let p = dir.0.join("a.tif");
    write(&p, (60, 90), 20, true, true);
    let good = std::fs::read(&p).unwrap();
    let mut seed = 7u64;
    for _ in 0..400 {
        let mut bad = good.clone();
        for _ in 0..3 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            // Cabecera, tablas de franjas y datos por igual.
            let tail = 160.min(bad.len());
            let i = if seed & 1 == 0 {
                bad.len() - 1 - (seed >> 8) as usize % tail
            } else {
                (seed >> 8) as usize % bad.len()
            };
            bad[i] = (seed >> 40) as u8;
        }
        std::fs::write(&p, &bad).unwrap();
        if let Err(e) = read(&p, None) {
            assert!(!matches!(e, FloRastError::Internal { .. }), "{e}");
        }
    }
}
