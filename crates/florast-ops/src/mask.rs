// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Máscaras: banda de calidad (SCL de Sentinel-2), valores y rangos.

use florast_core::Raster;

/// Clases SCL de Sentinel-2 L2A que se descartan en el caso emblemático:
/// 3 sombra de nube, 8 nube de probabilidad media, 9 nube de probabilidad
/// alta, 10 cirro.
pub const SCL_CLOUDS: [f64; 4] = [3.0, 8.0, 9.0, 10.0];

/// Clases SCL sin dato o inválidas: 0 sin dato, 1 saturado o defectuoso.
pub const SCL_INVALID: [f64; 2] = [0.0, 1.0];

/// 1 donde la clase SCL no está en `exclude`, 0 donde está (sin dato donde
/// SCL no tiene dato).
pub fn scl_keep(scl: &Raster, exclude: &[f64]) -> Raster {
    scl.is_in(exclude).logical_not()
}

/// `value` sin dato donde la clase SCL está en `exclude`.
pub fn mask_scl(value: &Raster, scl: &Raster, exclude: &[f64]) -> Raster {
    value.mask(&scl_keep(scl, exclude))
}

/// `value` sin dato donde vale alguno de `values`.
pub fn mask_values(value: &Raster, values: &[f64]) -> Raster {
    value.mask(&value.is_in(values).logical_not())
}

/// `value` sin dato fuera de `[min, max]`.
pub fn mask_outside(value: &Raster, min: f64, max: f64) -> Raster {
    value.mask(&value.greater_equal(min).and(value.less_equal(max)))
}
