// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Métricas de segmentación a partir de una matriz de confusión.
//!
//! Se acumula píxel a píxel (clase real, clase predicha); los píxeles con la
//! clase real "ignorar" (255, p. ej. sin dato) no cuentan. De la matriz salen,
//! por clase, IoU, F1 (= Dice), precisión y exhaustividad (recall), y la
//! exactitud global. Una clase que no aparece ni en la verdad ni en la
//! predicción tiene métricas `None` (no 0 ni 1: no hay con qué medirla).

use serde::Serialize;

/// Clase real que no se evalúa.
pub const IGNORE: u8 = 255;

/// Matriz de confusión `clases × clases` (fila = real, columna = predicha).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Confusion {
    n: usize,
    m: Vec<u64>,
}

/// Métricas de una clase.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClassMetrics {
    /// Intersección sobre unión.
    pub iou: Option<f64>,
    /// F1 (igual al coeficiente de Dice).
    pub f1: Option<f64>,
    /// Precisión: de lo predicho como esta clase, cuánto lo era.
    pub precision: Option<f64>,
    /// Exhaustividad: de lo que era esta clase, cuánto se encontró.
    pub recall: Option<f64>,
    /// Píxeles reales de la clase.
    pub support: u64,
}

fn ratio(a: u64, b: u64) -> Option<f64> {
    (b > 0).then(|| a as f64 / b as f64)
}

impl Confusion {
    /// Matriz vacía para `classes` clases.
    pub fn new(classes: usize) -> Self {
        Self {
            n: classes,
            m: vec![0; classes * classes],
        }
    }

    /// Suma pares (real, predicha). Los reales `IGNORE` y los valores fuera
    /// de rango se saltan.
    pub fn add(&mut self, truth: impl IntoIterator<Item = u8>, pred: impl IntoIterator<Item = u8>) {
        for (t, p) in truth.into_iter().zip(pred) {
            let (t, p) = (usize::from(t), usize::from(p));
            if t < self.n && p < self.n {
                self.m[t * self.n + p] += 1;
            }
        }
    }

    /// Une otra matriz del mismo tamaño.
    pub fn merge(&mut self, o: &Confusion) {
        if o.n == self.n {
            self.m.iter_mut().zip(&o.m).for_each(|(a, b)| *a += b);
        }
    }

    fn at(&self, t: usize, p: usize) -> u64 {
        self.m[t * self.n + p]
    }

    /// Píxeles evaluados.
    pub fn total(&self) -> u64 {
        self.m.iter().sum()
    }

    /// Exactitud global.
    pub fn accuracy(&self) -> Option<f64> {
        ratio((0..self.n).map(|k| self.at(k, k)).sum(), self.total())
    }

    /// Métricas de la clase `k`.
    pub fn class(&self, k: usize) -> ClassMetrics {
        let tp = self.at(k, k);
        let real: u64 = (0..self.n).map(|p| self.at(k, p)).sum();
        let pred: u64 = (0..self.n).map(|t| self.at(t, k)).sum();
        let (fn_, fp) = (real - tp, pred - tp);
        ClassMetrics {
            iou: ratio(tp, tp + fp + fn_),
            f1: ratio(2 * tp, 2 * tp + fp + fn_),
            precision: ratio(tp, pred),
            recall: ratio(tp, real),
            support: real,
        }
    }

    /// IoU medio de las clases con métrica definida.
    pub fn mean_iou(&self) -> Option<f64> {
        let v: Vec<f64> = (0..self.n).filter_map(|k| self.class(k).iou).collect();
        (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn known_counts() {
        let mut c = Confusion::new(2);
        // real:  1 1 1 0 0 0 255
        // pred:  1 1 0 1 0 0 1
        c.add([1, 1, 1, 0, 0, 0, IGNORE], [1, 1, 0, 1, 0, 0, 1]);
        assert_eq!(c.total(), 6);
        let k = c.class(1);
        // tp 2, fp 1, fn 1 → IoU 2/4, F1 4/6.
        assert_eq!(k.iou, Some(0.5));
        assert!((k.f1.unwrap() - 4.0 / 6.0).abs() < 1e-12);
        assert_eq!(k.precision, Some(2.0 / 3.0));
        assert_eq!(k.support, 3);
        assert_eq!(c.accuracy(), Some(4.0 / 6.0));
        assert_eq!(c.mean_iou(), Some(0.5));
    }

    #[test]
    fn absent_class_has_no_metric() {
        let mut c = Confusion::new(3);
        c.add([0, 1], [0, 1]);
        assert_eq!(c.class(2).iou, None);
        assert_eq!(c.mean_iou(), Some(1.0));
        let mut d = Confusion::new(3);
        d.merge(&c);
        assert_eq!(d, c);
    }
}
