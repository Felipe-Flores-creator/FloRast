// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! División train/val/test **espacialmente separada**.
//!
//! El ráster se parte en bloques cuadrados de `block` píxeles. Cada bloque
//! se asigna entero a una división con un sorteo determinista (semilla). Un
//! chip pertenece a la división de su bloque solo si cabe **entero** dentro
//! de él; los chips que cruzan el borde entre dos bloques se descartan. Así
//! dos chips de distinta división nunca comparten un píxel, y la
//! autocorrelación espacial no infla las métricas de prueba.
//!
//! Para no perder muchos chips conviene que `block` sea varias veces el
//! tamaño del chip y múltiplo de su paso.

use florast_core::{FloRastError, Result, Window};

/// División de un chip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Split {
    /// Entrenamiento.
    Train,
    /// Validación.
    Val,
    /// Prueba.
    Test,
}

impl Split {
    /// Nombre corto (`"train"`, `"val"`, `"test"`).
    pub fn name(self) -> &'static str {
        match self {
            Split::Train => "train",
            Split::Val => "val",
            Split::Test => "test",
        }
    }
}

/// División espacial por bloques.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialSplit {
    block: usize,
    train: f64,
    val: f64,
    seed: u64,
}

/// SplitMix64: mezcla rápida y bien repartida (dominio público).
pub(crate) fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Número en `[0, 1)` a partir de 53 bits de `h`.
pub(crate) fn unit(h: u64) -> f64 {
    (h >> 11) as f64 / (1u64 << 53) as f64
}

impl SpatialSplit {
    /// Bloques de `block` píxeles; fracciones de bloques para entrenamiento
    /// y validación (el resto va a prueba).
    pub fn new(block: usize, train: f64, val: f64, seed: u64) -> Result<Self> {
        let ok = |f: f64| f.is_finite() && (0.0..=1.0).contains(&f);
        if block == 0 || !ok(train) || !ok(val) || train + val > 1.0 + 1e-9 {
            return Err(FloRastError::InvalidInput(format!(
                "división espacial inválida: bloque {block} px, train {train}, val {val} \
                 (las fracciones deben estar en [0, 1] y sumar como máximo 1)"
            )));
        }
        Ok(Self {
            block,
            train,
            val,
            seed,
        })
    }

    /// Lado del bloque (píxeles).
    pub fn block(&self) -> usize {
        self.block
    }

    /// División del bloque `(columna, fila)` de bloques.
    pub fn of_block(&self, bx: usize, by: usize) -> Split {
        let h = mix(self.seed ^ mix(bx as u64) ^ mix((by as u64) ^ 0xA5A5_A5A5_0000_0000));
        let u = unit(h);
        if u < self.train {
            Split::Train
        } else if u < self.train + self.val {
            Split::Val
        } else {
            Split::Test
        }
    }

    /// División del chip `w`, o `None` si cruza el borde entre bloques.
    pub fn assign(&self, w: Window) -> Option<Split> {
        if w.width == 0 || w.height == 0 {
            return None;
        }
        let b = self.block;
        let (bx, by) = (w.col / b, w.row / b);
        let inside = (w.col + w.width - 1) / b == bx && (w.row + w.height - 1) / b == by;
        inside.then(|| self.of_block(bx, by))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::ChipGrid;

    #[test]
    fn chips_of_different_splits_never_share_pixels() {
        let s = SpatialSplit::new(16, 0.6, 0.2, 7).unwrap();
        let g = ChipGrid::new(100, 70, 8, 4).unwrap();
        let chips: Vec<_> = g
            .windows()
            .filter_map(|w| s.assign(w).map(|sp| (w, sp)))
            .collect();
        assert!(!chips.is_empty());
        for (a, sa) in &chips {
            for (b, sb) in &chips {
                if sa != sb {
                    assert!(a.intersect(b).is_none(), "{a:?} {sa:?} vs {b:?} {sb:?}");
                }
            }
        }
    }

    #[test]
    fn deterministic_and_roughly_proportional() {
        let s = SpatialSplit::new(10, 0.7, 0.15, 42).unwrap();
        let mut n = [0usize; 3];
        for by in 0..100 {
            for bx in 0..100 {
                assert_eq!(s.of_block(bx, by), s.of_block(bx, by));
                n[s.of_block(bx, by) as usize] += 1;
            }
        }
        let f = |k: usize| n[k] as f64 / 10_000.0;
        assert!((f(0) - 0.7).abs() < 0.02, "{n:?}");
        assert!((f(1) - 0.15).abs() < 0.02, "{n:?}");
        let other = SpatialSplit::new(10, 0.7, 0.15, 43).unwrap();
        assert!((0..100).any(|i| s.of_block(i, 0) != other.of_block(i, 0)));
    }

    #[test]
    fn rejects_bad_fractions() {
        assert!(SpatialSplit::new(0, 0.5, 0.2, 0).is_err());
        assert!(SpatialSplit::new(8, 0.9, 0.2, 0).is_err());
        assert!(SpatialSplit::new(8, f64::NAN, 0.2, 0).is_err());
    }
}
