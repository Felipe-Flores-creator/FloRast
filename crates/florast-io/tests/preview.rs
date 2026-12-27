// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Vista por teselas (`Preview`): con y sin overviews.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::path::Path;

use common::TempDir;
use florast_core::*;
use florast_io::{CogSource, Preview, StoreOptions};

/// TIFF de 8 bits sin comprimir con una IFD por imagen `(ancho, alto, bandas,
/// NewSubfileType, píxeles)`. `nodata` va solo en la primera.
fn tiff(path: &Path, images: &[(u32, u32, u16, u32, Vec<u8>)], nodata: Option<&str>) {
    let mut f = b"II\x2a\0\0\0\0\0".to_vec();
    let mut link = 4;
    for (i, (w, h, bands, sub, px)) in images.iter().enumerate() {
        assert_eq!(px.len(), (*w * *h) as usize * *bands as usize);
        let data = f.len() as u32;
        f.extend(px);
        let bits = f.len() as u32;
        (0..*bands).for_each(|_| f.extend(8u16.to_le_bytes()));
        let text = f.len() as u32;
        let nd = nodata.filter(|_| i == 0).map(|s| format!("{s}\0\0\0\0\0"));
        f.extend(nd.iter().flat_map(|s| s.bytes()));
        f.resize(f.len().next_multiple_of(2), 0);
        let bits = if *bands == 1 { 8 } else { bits };
        let photometric = if *bands >= 3 { 2 } else { 1 };
        let mut tags: Vec<(u16, u16, u32, u32)> = vec![
            (254, 4, 1, *sub),
            (256, 4, 1, *w),
            (257, 4, 1, *h),
            (258, 3, u32::from(*bands), bits),
            (259, 3, 1, 1),
            (262, 3, 1, photometric),
            (273, 4, 1, data),
            (277, 3, 1, u32::from(*bands)),
            (278, 4, 1, *h),
            (279, 4, 1, px.len() as u32),
        ];
        if *bands == 4 {
            tags.push((338, 3, 1, 2)); // la cuarta banda es alfa
        }
        if let Some(s) = nd {
            tags.push((42113, 2, s.len() as u32, text));
        }
        let ifd = f.len() as u32;
        f[link..link + 4].copy_from_slice(&ifd.to_le_bytes());
        f.extend((tags.len() as u16).to_le_bytes());
        for (tag, kind, n, v) in tags {
            f.extend(tag.to_le_bytes());
            f.extend(kind.to_le_bytes());
            f.extend(n.to_le_bytes());
            f.extend(v.to_le_bytes());
        }
        link = f.len();
        f.extend([0; 4]);
    }
    std::fs::write(path, f).unwrap();
}

struct Open {
    engine: Engine,
    view: Preview,
}

const FULL: [(f64, f64); 3] = [(0.0, 255.0); 3];

impl Open {
    fn new(path: &Path) -> Self {
        let engine = Engine::new(EngineOptions {
            compute_threads: Some(2),
            memory: MemoryLimit::Bytes(64 << 20),
            ..Default::default()
        })
        .unwrap();
        let src = engine
            .io_handle()
            .block_on(CogSource::open(
                path.to_str().unwrap(),
                &StoreOptions::default(),
            ))
            .unwrap();
        Self {
            engine,
            view: Preview::new(src),
        }
    }
    fn ctx(&self) -> SourceCtx<'_> {
        SourceCtx {
            cache: self.engine.tile_cache(),
            compute: self.engine.compute(),
            budget: self.engine.memory_budget(),
        }
    }
    fn tile(&self, zxy: (u32, usize, usize), bands: [usize; 3]) -> Result<Vec<u8>> {
        self.engine.io_handle().block_on(self.view.tile(
            zxy,
            bands,
            FULL,
            &self.ctx(),
            &CancelToken::new(),
        ))
    }
}

fn at(t: &[u8], r: usize, c: usize) -> [u8; 4] {
    t[(r * 256 + c) * 4..][..4].try_into().unwrap()
}

/// Rampa: cada píxel dice su posición.
fn ramp(w: u32, h: u32) -> Vec<u8> {
    (0..h)
        .flat_map(|r| (0..w).map(move |c| ((c / 2 + r) % 200) as u8 + 1))
        .collect()
}

#[test]
fn full_resolution_tiles_show_the_exact_pixels() {
    let d = TempDir::new("preview-full");
    let p = d.0.join("a.tif");
    tiff(&p, &[(300, 270, 1, 0, ramp(300, 270))], None);
    let o = Open::new(&p);
    assert_eq!((o.view.max_zoom(), o.view.overview_count()), (1, 0));
    let want = |r: usize, c: usize| ((c / 2 + r) % 200) as u8 + 1;
    let t = o.tile((0, 1, 1), [0, 0, 0]).unwrap();
    for (r, c) in [(0, 0), (13, 43), (5, 20)] {
        let v = want(256 + r, 256 + c);
        assert_eq!(at(&t, r, c), [v, v, v, 255]);
    }
    // Fuera del ráster: transparente.
    assert_eq!(at(&t, 14, 0), [0; 4]);
    assert_eq!(at(&t, 0, 44), [0; 4]);
    assert!(o.tile((0, 9, 9), [0; 3]).unwrap().iter().all(|&v| v == 0));
    // Sin overviews, alejar promedia 2 × 2: ((c/2 + r) + … ) / 4.
    let t = o.tile((1, 0, 0), [0; 3]).unwrap();
    assert_eq!(at(&t, 0, 0)[0], 2); // 1, 1, 2, 2 → 1,5 → 2
    assert_eq!(at(&t, 134, 149)[3], 255);
    assert_eq!(at(&t, 135, 0)[3], 0);
    // Errores claros.
    assert!(o.tile((0, 0, 0), [0, 1, 0]).is_err());
    assert!(o.tile((9, 0, 0), [0; 3]).is_err());
    // Solo queda ocupada la caché.
    o.engine.tile_cache().clear();
    assert_eq!(o.engine.memory_budget().used(), 0);
}

#[test]
fn overviews_are_used_only_when_they_are_enough() {
    let d = TempDir::new("preview-ovr");
    let p = d.0.join("a.tif");
    // Cada nivel con su propio color, para saber cuál se leyó. 1001 impar: el
    // tamaño de las overviews se redondea.
    tiff(
        &p,
        &[
            (1001, 600, 1, 0, vec![10; 1001 * 600]),
            (501, 300, 1, 1, vec![20; 501 * 300]),
            (501, 300, 1, 5, vec![99; 501 * 300]), // máscara: se ignora
            (251, 150, 1, 1, vec![30; 251 * 150]),
            (90, 90, 1, 1, vec![77; 90 * 90]), // otra proporción: se ignora
        ],
        None,
    );
    let o = Open::new(&p);
    assert_eq!((o.view.overview_count(), o.view.max_zoom()), (2, 2));
    for (z, v) in [(0, 10), (1, 20), (2, 30)] {
        assert_eq!(at(&o.tile((z, 0, 0), [0; 3]).unwrap(), 0, 0)[0], v, "z={z}");
    }
    // Sin huecos en la última columna y fila.
    let t = o.tile((2, 0, 0), [0; 3]).unwrap();
    assert_eq!(at(&t, 149, 250), [30, 30, 30, 255]);
    assert_eq!(at(&t, 149, 251)[3], 0);
}

#[test]
fn alpha_and_nodata_are_transparent() {
    let d = TempDir::new("preview-alpha");
    let p = d.0.join("rgba.tif");
    let px: Vec<u8> = (0..256)
        .flat_map(|i| [10, 20, 30, if i < 128 { 0 } else { 255 }])
        .collect();
    tiff(&p, &[(16, 16, 4, 0, px)], None);
    let o = Open::new(&p);
    assert_eq!(o.view.alpha_band(), Some(3));
    let t = o.tile((0, 0, 0), [2, 1, 0]).unwrap();
    assert_eq!(at(&t, 0, 0), [0; 4]);
    assert_eq!(at(&t, 8, 0), [30, 20, 10, 255]);

    // El valor sin dato (255) solo es transparente si está en las tres bandas.
    let p = d.0.join("nd.tif");
    let px: Vec<u8> = (0..256)
        .flat_map(|i| {
            if i < 128 {
                [255, 255, 255]
            } else {
                [255, 20, 30]
            }
        })
        .collect();
    tiff(&p, &[(16, 16, 3, 0, px)], Some("255"));
    let o = Open::new(&p);
    let t = o.tile((0, 0, 0), [0, 1, 2]).unwrap();
    assert_eq!(at(&t, 0, 0), [0; 4]);
    assert_eq!(at(&t, 8, 0), [255, 20, 30, 255]);
    let r = o
        .engine
        .io_handle()
        .block_on(o.view.ranges(&o.ctx(), &CancelToken::new()))
        .unwrap();
    assert_eq!(r, [(0.0, 1.0), (20.0, 20.0), (30.0, 30.0)]);
}
