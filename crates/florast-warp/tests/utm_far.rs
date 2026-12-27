// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Exactitud de la reproyección UTM → UTM muy lejos del meridiano central.
//!
//! Puntos reales: copas del subconjunto NEON (Zenodo 15420565) que se guardaron
//! en UTM 11 aunque están en New Hampshire (zona 19), Alaska (6) y Maryland (18),
//! es decir a 40–66° del meridiano de la zona 11. Referencia: pyproj 3.7 / PROJ 9.5.1.
#![allow(clippy::unwrap_used)]

use florast_core::Crs;
use florast_warp::CrsTransform;

const REF: [(f64, f64, u32, f64, f64); 9] = [
    (4131767.95108406, 6008195.531240578, 32619, 316756.4385066621, 4881261.07328888),
    (4131768.075997062, 6008198.393583258, 32619, 316758.0053055947, 4881262.9665042665),
    (4131764.412153873, 6008200.870779629, 32619, 316756.78124392265, 4881266.557085127),
    (-888045.004982036, 7573756.17111499, 32606, 472401.5588424162, 7226524.8815760175),
    (-888039.962572047, 7573752.441952394, 32606, 472407.61317691085, 7226523.94358053),
    (-888037.9263930907, 7573757.263469828, 32606, 472407.1868153294, 7226529.038601462),
    (4050391.5531518464, 5169710.176903736, 32618, 365167.054096542, 4303779.63703008),
    (4050398.026369458, 5169709.4961111965, 32618, 365171.6461777819, 4303776.402608425),
    (4050395.981126381, 5169707.083492955, 32618, 365169.09058507276, 4303775.44426117),
];

#[test]
fn far_from_central_meridian_matches_proj() {
    let mut worst = 0f64;
    for (x, y, to, ex, ey) in REF {
        let t = CrsTransform::new(Crs::Epsg(32611), Crs::Epsg(to)).unwrap();
        let mut p = [(x, y)];
        t.apply(&mut p);
        let d = ((p[0].0 - ex).powi(2) + (p[0].1 - ey).powi(2)).sqrt();
        println!("EPSG:{to}: diferencia con PROJ {d:.2e} m");
        worst = worst.max(d);
    }
    println!("peor diferencia: {worst:.2e} m");
    // Píxel de las ortofotos NEON: 0,1 m.
    assert!(worst < 1e-3, "peor diferencia {worst} m");
}
