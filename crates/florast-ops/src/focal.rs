// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Operaciones focales: pendiente y orientación (Horn, como `gdaldem`) y
//! estadísticas en ventana móvil.
//!
//! Bordes: fuera del ráster el valor es sin dato. Pendiente y orientación
//! dan sin dato si falta cualquiera de los 9 vecinos (como `gdaldem` sin
//! `-compute_edges`); las estadísticas móviles ignoran los vecinos sin dato.

use florast_core::{FloRastError, FocalCtx, FocalKernel, Result};
use ndarray::{ArrayView2, ArrayViewMut2};

/// Ventana 3×3 alrededor de `(r + 1, c + 1)` de `input`, en el orden de GDAL
/// (filas de norte a sur): `[a b c / d e f / g h i]`.
#[inline]
fn win3(input: &ArrayView2<'_, f64>, r: usize, c: usize) -> Option<[f64; 9]> {
    let mut w = [0.0; 9];
    for dy in 0..3 {
        for dx in 0..3 {
            let v = input[[r + dy, c + dx]];
            if v.is_nan() {
                return None;
            }
            w[dy * 3 + dx] = v;
        }
    }
    Some(w)
}

fn check_shapes(input: &ArrayView2<'_, f64>, out: &ArrayViewMut2<'_, f64>, r: usize) -> Result<()> {
    let (h, w) = out.dim();
    if input.dim() != (h + 2 * r, w + 2 * r) {
        return Err(FloRastError::internal(format!(
            "área focal de {:?} para una salida de {h}×{w} y radio {r}",
            input.dim()
        )));
    }
    Ok(())
}

/// Pendiente (método de Horn) en grados, como `gdaldem slope`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slope {
    /// Razón entre unidades verticales y horizontales (`gdaldem -s`): 1 si la
    /// elevación y el CRS están en metros; ≈ 111120 para grados y metros.
    pub scale: f64,
}

impl Default for Slope {
    fn default() -> Self {
        Self { scale: 1.0 }
    }
}

impl FocalKernel for Slope {
    fn name(&self) -> String {
        "Pendiente".into()
    }
    fn radius(&self) -> usize {
        1
    }
    fn apply(
        &self,
        input: ArrayView2<'_, f64>,
        mut out: ArrayViewMut2<'_, f64>,
        ctx: &FocalCtx<'_>,
    ) -> Result<()> {
        check_shapes(&input, &out, 1)?;
        let (inv_ew, inv_ns) = (1.0 / ctx.pixel_size.0, 1.0 / ctx.pixel_size.1);
        let (h, w) = out.dim();
        for r in 0..h {
            ctx.cancel.check()?;
            for c in 0..w {
                out[[r, c]] = match win3(&input, r, c) {
                    None => f64::NAN,
                    Some(a) => {
                        let dx =
                            ((a[0] + a[3] + a[3] + a[6]) - (a[2] + a[5] + a[5] + a[8])) * inv_ew;
                        let dy =
                            ((a[6] + a[7] + a[7] + a[8]) - (a[0] + a[1] + a[1] + a[2])) * inv_ns;
                        let key = dx * dx + dy * dy;
                        (key.sqrt() / (8.0 * self.scale)).atan().to_degrees()
                    }
                };
            }
        }
        Ok(())
    }
}

/// Orientación (método de Horn) en grados de azimut (0 = norte, sentido
/// horario), como `gdaldem aspect`. Sin dato en zonas planas.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Aspect;

impl FocalKernel for Aspect {
    fn name(&self) -> String {
        "Orientación".into()
    }
    fn radius(&self) -> usize {
        1
    }
    fn apply(
        &self,
        input: ArrayView2<'_, f64>,
        mut out: ArrayViewMut2<'_, f64>,
        ctx: &FocalCtx<'_>,
    ) -> Result<()> {
        check_shapes(&input, &out, 1)?;
        let (h, w) = out.dim();
        for r in 0..h {
            ctx.cancel.check()?;
            for c in 0..w {
                out[[r, c]] = match win3(&input, r, c) {
                    None => f64::NAN,
                    Some(a) => {
                        let dx = (a[2] + a[5] + a[5] + a[8]) - (a[0] + a[3] + a[3] + a[6]);
                        let dy = (a[6] + a[7] + a[7] + a[8]) - (a[0] + a[1] + a[1] + a[2]);
                        if dx == 0.0 && dy == 0.0 {
                            f64::NAN
                        } else {
                            // Misma aritmética que GDAL (en f32).
                            let mut asp = dy.atan2(-dx).to_degrees() as f32;
                            asp = if asp > 90.0 { 450.0 - asp } else { 90.0 - asp };
                            if asp == 360.0 {
                                asp = 0.0;
                            }
                            f64::from(asp)
                        }
                    }
                };
            }
        }
        Ok(())
    }
}

/// Estadístico de una ventana móvil.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stat {
    /// Media.
    Mean,
    /// Mínimo.
    Min,
    /// Máximo.
    Max,
}

/// Estadístico en una ventana cuadrada de `(2·radio + 1)²` píxeles, que
/// ignora los vecinos sin dato (sin dato si no hay ninguno válido).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Moving {
    /// Estadístico.
    pub stat: Stat,
    /// Radio en píxeles (≥ 1).
    pub radius: usize,
}

impl FocalKernel for Moving {
    fn name(&self) -> String {
        format!("{:?}Móvil[r={}]", self.stat, self.radius)
    }
    fn radius(&self) -> usize {
        self.radius
    }
    fn apply(
        &self,
        input: ArrayView2<'_, f64>,
        mut out: ArrayViewMut2<'_, f64>,
        ctx: &FocalCtx<'_>,
    ) -> Result<()> {
        let k = self.radius;
        check_shapes(&input, &out, k)?;
        let (h, w) = out.dim();
        for r in 0..h {
            ctx.cancel.check()?;
            for c in 0..w {
                let (mut n, mut acc) = (0usize, 0.0f64);
                let (mut lo, mut hi) = (f64::INFINITY, f64::NEG_INFINITY);
                for dy in 0..=2 * k {
                    for dx in 0..=2 * k {
                        let v = input[[r + dy, c + dx]];
                        if !v.is_nan() {
                            n += 1;
                            acc += v;
                            lo = lo.min(v);
                            hi = hi.max(v);
                        }
                    }
                }
                out[[r, c]] = if n == 0 {
                    f64::NAN
                } else {
                    match self.stat {
                        Stat::Mean => acc / n as f64,
                        Stat::Min => lo,
                        Stat::Max => hi,
                    }
                };
            }
        }
        Ok(())
    }
}
