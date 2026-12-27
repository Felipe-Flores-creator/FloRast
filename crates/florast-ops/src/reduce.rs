// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Reducciones por píxel de varias entradas (series temporales). Solo cuentan
//! los valores válidos; sin ninguno, el resultado es sin dato (salvo
//! [`Count`], que da 0). Las definiciones siguen a NumPy (`nanmedian`,
//! `nanpercentile` con interpolación lineal, `nanmean`).

use florast_core::{FloRastError, Reducer, Result};

fn sort(v: &mut [f64]) {
    v.sort_unstable_by(f64::total_cmp);
}

/// Interpolación lineal como `numpy` (`_lerp`).
#[inline]
fn lerp(a: f64, b: f64, t: f64) -> f64 {
    let d = b - a;
    if t >= 0.5 {
        b - d * (1.0 - t)
    } else {
        a + d * t
    }
}

/// Mediana (media de los dos centrales si hay un número par).
#[derive(Debug, Clone, Copy, Default)]
pub struct Median;

impl Reducer for Median {
    fn name(&self) -> String {
        "Mediana".into()
    }
    fn reduce(&self, v: &mut [f64]) -> f64 {
        let n = v.len();
        if n == 0 {
            return f64::NAN;
        }
        sort(v);
        if n % 2 == 1 {
            v[n / 2]
        } else {
            (v[n / 2 - 1] + v[n / 2]) / 2.0
        }
    }
}

/// Percentil `q ∈ [0, 100]` con interpolación lineal.
#[derive(Debug, Clone, Copy)]
pub struct Percentile {
    q: f64,
}

impl Percentile {
    /// Crea el percentil `q` (0–100).
    pub fn new(q: f64) -> Result<Self> {
        if !(0.0..=100.0).contains(&q) {
            return Err(FloRastError::InvalidInput(format!(
                "percentil {q} fuera de [0, 100]"
            )));
        }
        Ok(Self { q })
    }
}

impl Reducer for Percentile {
    fn name(&self) -> String {
        format!("Percentil[{}]", self.q)
    }
    fn reduce(&self, v: &mut [f64]) -> f64 {
        let n = v.len();
        if n == 0 {
            return f64::NAN;
        }
        sort(v);
        let pos = self.q / 100.0 * (n - 1) as f64;
        let lo = pos.floor() as usize;
        let hi = (lo + 1).min(n - 1);
        lerp(v[lo], v[hi], pos - lo as f64)
    }
}

/// Media.
#[derive(Debug, Clone, Copy, Default)]
pub struct Mean;

impl Reducer for Mean {
    fn name(&self) -> String {
        "Media".into()
    }
    fn reduce(&self, v: &mut [f64]) -> f64 {
        if v.is_empty() {
            return f64::NAN;
        }
        v.iter().sum::<f64>() / v.len() as f64
    }
}

/// Mínimo.
#[derive(Debug, Clone, Copy, Default)]
pub struct Min;

impl Reducer for Min {
    fn name(&self) -> String {
        "Mínimo".into()
    }
    fn reduce(&self, v: &mut [f64]) -> f64 {
        v.iter().copied().reduce(f64::min).unwrap_or(f64::NAN)
    }
}

/// Máximo.
#[derive(Debug, Clone, Copy, Default)]
pub struct Max;

impl Reducer for Max {
    fn name(&self) -> String {
        "Máximo".into()
    }
    fn reduce(&self, v: &mut [f64]) -> f64 {
        v.iter().copied().reduce(f64::max).unwrap_or(f64::NAN)
    }
}

/// Número de valores válidos.
#[derive(Debug, Clone, Copy, Default)]
pub struct Count;

impl Reducer for Count {
    fn name(&self) -> String {
        "Conteo".into()
    }
    fn reduce(&self, v: &mut [f64]) -> f64 {
        v.len() as f64
    }
}
