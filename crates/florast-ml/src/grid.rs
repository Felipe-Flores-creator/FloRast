// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Grilla de chips: ventanas cuadradas de lado fijo, con solape, que cubren
//! todo el ráster.
//!
//! Los chips avanzan de `stride` en `stride` píxeles; la última fila y la
//! última columna se pegan al borde del ráster para cubrirlo entero sin
//! chips más chicos (todos miden `size × size`). El orden es por filas, de
//! arriba abajo y de izquierda a derecha, y es siempre el mismo.

use florast_core::{FloRastError, Result, Window};

/// Grilla de chips de `size × size` píxeles cada `stride` píxeles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChipGrid {
    width: usize,
    height: usize,
    size: usize,
    stride: usize,
    cols: usize,
    rows: usize,
}

/// Posiciones de inicio en un eje de largo `len`.
fn starts(len: usize, size: usize, stride: usize) -> usize {
    // Último inicio = len - size; los anteriores cada `stride`.
    (len - size).div_ceil(stride) + 1
}

impl ChipGrid {
    /// Grilla para un ráster de `width × height`. `stride` debe estar entre
    /// 1 y `size` (con `stride < size` los chips se solapan).
    pub fn new(width: usize, height: usize, size: usize, stride: usize) -> Result<Self> {
        if size == 0 || stride == 0 || stride > size {
            return Err(FloRastError::InvalidInput(format!(
                "chips de {size} px cada {stride} px: el paso debe estar entre 1 y el tamaño"
            )));
        }
        if width < size || height < size {
            return Err(FloRastError::InvalidInput(format!(
                "el ráster ({width}×{height}) es más chico que un chip ({size}×{size})"
            )));
        }
        Ok(Self {
            width,
            height,
            size,
            stride,
            cols: starts(width, size, stride),
            rows: starts(height, size, stride),
        })
    }

    /// Lado del chip (píxeles).
    pub fn size(&self) -> usize {
        self.size
    }

    /// Número de chips.
    pub fn len(&self) -> usize {
        self.cols * self.rows
    }

    /// `true` si no hay chips (nunca ocurre con una grilla válida).
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Ventana del chip `i` (en orden por filas), si existe.
    pub fn window(&self, i: usize) -> Option<Window> {
        if i >= self.len() {
            return None;
        }
        let at = |k: usize, len: usize| (k * self.stride).min(len - self.size);
        Some(Window::new(
            at(i % self.cols, self.width),
            at(i / self.cols, self.height),
            self.size,
            self.size,
        ))
    }

    /// Todas las ventanas, en orden por filas.
    pub fn windows(&self) -> impl Iterator<Item = Window> + '_ {
        (0..self.len()).filter_map(|i| self.window(i))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn covers_every_pixel_with_full_chips() {
        for (w, h, size, stride) in [(10, 7, 4, 4), (10, 7, 4, 3), (8, 8, 8, 8), (33, 20, 8, 5)] {
            let g = ChipGrid::new(w, h, size, stride).unwrap();
            let mut seen = vec![false; w * h];
            for win in g.windows() {
                assert_eq!((win.width, win.height), (size, size));
                assert!(win.col + size <= w && win.row + size <= h);
                for r in win.row..win.row + size {
                    for c in win.col..win.col + size {
                        seen[r * w + c] = true;
                    }
                }
            }
            assert!(seen.iter().all(|&s| s), "{w}×{h} chip {size} paso {stride}");
        }
    }

    #[test]
    fn exact_fit_has_no_duplicates() {
        let g = ChipGrid::new(12, 8, 4, 4).unwrap();
        assert_eq!(g.len(), 6);
        let cols: Vec<_> = g.windows().take(3).map(|w| w.col).collect();
        assert_eq!(cols, vec![0, 4, 8]);
    }

    #[test]
    fn rejects_bad_parameters() {
        assert!(ChipGrid::new(10, 10, 4, 0).is_err());
        assert!(ChipGrid::new(10, 10, 4, 5).is_err());
        assert!(ChipGrid::new(3, 10, 4, 4).is_err());
    }
}
