// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Reclasificación por rangos.

use std::sync::Arc;

use florast_core::{FloRastError, PixelFn, Raster, Result};

/// Regla `[min, max) → value`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rule {
    /// Límite inferior (incluido).
    pub min: f64,
    /// Límite superior (excluido).
    pub max: f64,
    /// Valor asignado.
    pub value: f64,
}

/// Tabla de reclasificación: gana la primera regla que contiene el valor.
#[derive(Debug, Clone, PartialEq)]
pub struct Reclassify {
    rules: Vec<Rule>,
    /// Valor fuera de todas las reglas: `None` = sin dato.
    default: Option<f64>,
}

impl Reclassify {
    /// Crea la tabla. Las reglas deben tener `min < max` (o `min == max`
    /// para un valor exacto) y límites que no sean NaN.
    pub fn new(rules: Vec<Rule>, default: Option<f64>) -> Result<Self> {
        for (i, r) in rules.iter().enumerate() {
            if r.min.is_nan() || r.max.is_nan() || r.min > r.max {
                return Err(FloRastError::InvalidInput(format!(
                    "regla de reclasificación {i} inválida: [{}, {}) → {}",
                    r.min, r.max, r.value
                )));
            }
        }
        Ok(Self { rules, default })
    }

    fn classify(&self, x: f64) -> f64 {
        if x.is_nan() {
            return f64::NAN;
        }
        for r in &self.rules {
            if (r.min == r.max && x == r.min) || (x >= r.min && x < r.max) {
                return r.value;
            }
        }
        self.default.unwrap_or(f64::NAN)
    }
}

impl PixelFn for Reclassify {
    fn name(&self) -> String {
        format!("Reclasificar[{} reglas]", self.rules.len())
    }
    fn apply(&self, x: &[f64], out: &mut [f64]) {
        for (o, &v) in out.iter_mut().zip(x) {
            *o = self.classify(v);
        }
    }
}

/// Reclasifica `value` con `table`.
pub fn reclassify(value: &Raster, table: Reclassify) -> Raster {
    value.map_pixels(Arc::new(table))
}
