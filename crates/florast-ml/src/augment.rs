// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Aumentos geométricos: el grupo diédrico D4 (giros de 0°, 90°, 180° y
//! 270° en sentido horario, con o sin espejo horizontal).
//!
//! En una imagen vista desde arriba (dron, satélite) no hay "arriba"
//! natural, así que estas ocho transformaciones son aumentos válidos y no
//! interpolan: mueven píxeles enteros, sin cambiar sus valores. Se aplican
//! exactamente igual a la imagen, la máscara y las cajas. Solo para chips
//! cuadrados.
//!
//! La elección es determinista: [`D4::sample`] depende de la semilla, la
//! época y el índice del chip, nunca del orden en que se leen los chips.

use florast_core::{FloRastError, Result};
use ndarray::{Array2, Array3, ArrayView2, ArrayView3, Axis};

use crate::labels::BoxLabel;
use crate::split::mix;

/// Una de las ocho transformaciones: primero el espejo (si hay) y luego
/// `rot` giros de 90° en sentido horario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct D4 {
    /// Giros de 90° en sentido horario (0 a 3).
    pub rot: u8,
    /// Espejo horizontal (izquierda ↔ derecha) antes de girar.
    pub flip: bool,
}

impl D4 {
    /// La identidad.
    pub const IDENTITY: D4 = D4 {
        rot: 0,
        flip: false,
    };

    /// Las ocho transformaciones.
    pub fn all() -> [D4; 8] {
        let mut out = [Self::IDENTITY; 8];
        for (i, d) in out.iter_mut().enumerate() {
            *d = D4 {
                rot: (i % 4) as u8,
                flip: i >= 4,
            };
        }
        out
    }

    /// Transformación sorteada para el chip `index` en la época `epoch`.
    pub fn sample(seed: u64, epoch: u64, index: u64) -> D4 {
        let h = mix(seed ^ mix(epoch ^ 0x5EED) ^ mix(index.wrapping_add(0xC0FFEE)));
        Self::all()[(h % 8) as usize]
    }

    /// La transformación inversa.
    pub fn inverse(self) -> D4 {
        if self.flip {
            // (R^k F)^-1 = F R^-k = R^k F.
            self
        } else {
            D4 {
                rot: (4 - self.rot % 4) % 4,
                flip: false,
            }
        }
    }

    /// Lleva el píxel `(fila, col)` de un chip de lado `n` a su posición
    /// transformada.
    fn pixel(self, n: usize, r: usize, c: usize) -> (usize, usize) {
        let (mut r, mut c) = (r, c);
        if self.flip {
            c = n - 1 - c;
        }
        for _ in 0..self.rot % 4 {
            (r, c) = (c, n - 1 - r);
        }
        (r, c)
    }

    /// Lleva un punto continuo `(x, y)` de un chip de lado `n`.
    fn point(self, n: f32, x: f32, y: f32) -> (f32, f32) {
        let (mut x, mut y) = (x, y);
        if self.flip {
            x = n - x;
        }
        for _ in 0..self.rot % 4 {
            (x, y) = (n - y, x);
        }
        (x, y)
    }

    /// Transforma una matriz cuadrada (máscara o una banda).
    pub fn apply2<T: Copy + Default>(self, a: ArrayView2<'_, T>) -> Result<Array2<T>> {
        let (h, w) = a.dim();
        if h != w {
            return Err(FloRastError::InvalidInput(format!(
                "los aumentos D4 requieren chips cuadrados ({w}×{h})"
            )));
        }
        let mut out = Array2::<T>::default((h, w));
        for ((r, c), &v) in a.indexed_iter() {
            let (r2, c2) = self.pixel(h, r, c);
            if let Some(d) = out.get_mut((r2, c2)) {
                *d = v;
            }
        }
        Ok(out)
    }

    /// Transforma una imagen `(bandas, filas, columnas)`.
    pub fn apply3<T: Copy + Default>(self, a: ArrayView3<'_, T>) -> Result<Array3<T>> {
        let (b, h, w) = a.dim();
        let mut out = Array3::<T>::default((b, h, w));
        for (k, band) in a.axis_iter(Axis(0)).enumerate() {
            let t = self.apply2(band)?;
            out.index_axis_mut(Axis(0), k).assign(&t);
        }
        Ok(out)
    }

    /// Transforma cajas de un chip de lado `n`.
    pub fn apply_boxes(self, n: usize, boxes: &[BoxLabel]) -> Vec<BoxLabel> {
        let n = n as f32;
        boxes
            .iter()
            .map(|b| {
                let (ax, ay) = self.point(n, b.x0, b.y0);
                let (bx, by) = self.point(n, b.x1, b.y1);
                BoxLabel {
                    x0: ax.min(bx),
                    y0: ay.min(by),
                    x1: ax.max(bx),
                    y1: ay.max(by),
                    class: b.class,
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn boxes_mask(n: usize, b: &[BoxLabel]) -> Array2<u8> {
        let mut m = Array2::zeros((n, n));
        for b in b {
            for r in b.y0 as usize..b.y1 as usize {
                for c in b.x0 as usize..b.x1 as usize {
                    m[[r, c]] = b.class;
                }
            }
        }
        m
    }

    #[test]
    fn rotation_is_clockwise() {
        let a = Array2::from_shape_vec((2, 2), vec![1, 2, 3, 4]).unwrap();
        let r = D4 {
            rot: 1,
            flip: false,
        }
        .apply2(a.view())
        .unwrap();
        // 1 2      3 1
        // 3 4  ->  4 2
        assert_eq!(r.into_raw_vec_and_offset().0, vec![3, 1, 4, 2]);
    }

    #[test]
    fn inverse_restores_and_all_are_distinct() {
        let a = Array2::from_shape_fn((5, 5), |(r, c)| (r * 5 + c) as u8);
        let mut seen = Vec::new();
        for d in D4::all() {
            let t = d.apply2(a.view()).unwrap();
            assert_eq!(d.inverse().apply2(t.view()).unwrap(), a, "{d:?}");
            assert!(!seen.contains(&t));
            seen.push(t);
        }
    }

    #[test]
    fn boxes_follow_pixels() {
        let n = 8;
        let b = vec![
            BoxLabel {
                x0: 1.0,
                y0: 0.0,
                x1: 4.0,
                y1: 2.0,
                class: 1,
            },
            BoxLabel {
                x0: 5.0,
                y0: 3.0,
                x1: 8.0,
                y1: 7.0,
                class: 2,
            },
        ];
        let m = boxes_mask(n, &b);
        for d in D4::all() {
            let want = d.apply2(m.view()).unwrap();
            let got = boxes_mask(n, &d.apply_boxes(n, &b));
            assert_eq!(got, want, "{d:?}");
        }
    }

    #[test]
    fn image_bands_move_together_and_sampling_is_stable() {
        let img = Array3::from_shape_fn((3, 4, 4), |(k, r, c)| (k * 100 + r * 4 + c) as u16);
        let d = D4 { rot: 3, flip: true };
        let t = d.apply3(img.view()).unwrap();
        for k in 0..3 {
            let band = d.apply2(img.index_axis(Axis(0), k)).unwrap();
            assert_eq!(t.index_axis(Axis(0), k), band);
        }
        assert_eq!(D4::sample(1, 2, 3), D4::sample(1, 2, 3));
        let counts = (0..8000).fold([0usize; 8], |mut acc, i| {
            let d = D4::sample(9, 0, i);
            acc[d.rot as usize + if d.flip { 4 } else { 0 }] += 1;
            acc
        });
        assert!(
            counts.iter().all(|&c| (850..1150).contains(&c)),
            "{counts:?}"
        );
        assert!(
            D4::IDENTITY
                .apply2(Array2::<u8>::zeros((2, 3)).view())
                .is_err()
        );
    }
}
