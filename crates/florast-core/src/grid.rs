// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Ventanas y grilla de bloques.

use crate::error::{FloRastError, Result};

/// Rectángulo de píxeles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Window {
    /// Columna inicial.
    pub col: usize,
    /// Fila inicial.
    pub row: usize,
    /// Ancho.
    pub width: usize,
    /// Alto.
    pub height: usize,
}

impl Window {
    /// Crea una ventana.
    pub fn new(col: usize, row: usize, width: usize, height: usize) -> Self {
        Self {
            col,
            row,
            width,
            height,
        }
    }

    /// Píxeles de la ventana.
    pub fn pixels(&self) -> usize {
        self.width * self.height
    }

    /// Intersección con otra ventana, si no es vacía.
    pub fn intersect(&self, o: &Window) -> Option<Window> {
        let c0 = self.col.max(o.col);
        let r0 = self.row.max(o.row);
        let c1 = (self.col + self.width).min(o.col + o.width);
        let r1 = (self.row + self.height).min(o.row + o.height);
        (c1 > c0 && r1 > r0).then(|| Window::new(c0, r0, c1 - c0, r1 - r0))
    }
}

/// Partición de un ráster en bloques regulares (los del borde pueden ser menores).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkGrid {
    width: usize,
    height: usize,
    block_width: usize,
    block_height: usize,
}

impl ChunkGrid {
    /// Crea una grilla para un ráster de `width × height` con bloques de `block_width × block_height`.
    pub fn new(
        width: usize,
        height: usize,
        block_width: usize,
        block_height: usize,
    ) -> Result<Self> {
        if width == 0 || height == 0 || block_width == 0 || block_height == 0 {
            return Err(FloRastError::InvalidInput(format!(
                "grilla de bloques inválida: ráster {width}×{height}, bloque {block_width}×{block_height}"
            )));
        }
        Ok(Self {
            width,
            height,
            block_width,
            block_height,
        })
    }

    /// Bloques en X.
    pub fn blocks_x(&self) -> usize {
        self.width.div_ceil(self.block_width)
    }

    /// Bloques en Y.
    pub fn blocks_y(&self) -> usize {
        self.height.div_ceil(self.block_height)
    }

    /// Número total de bloques.
    pub fn len(&self) -> usize {
        self.blocks_x() * self.blocks_y()
    }

    /// Siempre `false`: una grilla válida tiene al menos un bloque.
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Tamaño nominal del bloque (ancho, alto).
    pub fn block_size(&self) -> (usize, usize) {
        (self.block_width, self.block_height)
    }

    /// Tamaño del ráster (ancho, alto).
    pub fn raster_size(&self) -> (usize, usize) {
        (self.width, self.height)
    }

    /// Ventana del bloque (`bx`, `by`).
    pub fn window(&self, bx: usize, by: usize) -> Option<Window> {
        if bx >= self.blocks_x() || by >= self.blocks_y() {
            return None;
        }
        let col = bx * self.block_width;
        let row = by * self.block_height;
        Some(Window::new(
            col,
            row,
            self.block_width.min(self.width - col),
            self.block_height.min(self.height - row),
        ))
    }

    /// Ventana del bloque con índice lineal `i` en orden fila-mayor.
    pub fn window_at(&self, i: usize) -> Option<Window> {
        let nx = self.blocks_x();
        self.window(i % nx, i / nx)
    }

    /// Índices de bloque recorridos por franjas de `rows` filas de bloques,
    /// columna por columna dentro de cada franja: (0,0), (0,1), (1,0), (1,1)…
    /// en coordenadas (columna, fila). Los bloques que comparten teselas de
    /// origen (teselas mayores que el bloque) quedan seguidos, y la caché las
    /// reutiliza antes de desalojarlas. Con `rows <= 1` es el orden fila-mayor.
    pub fn strip_order(&self, rows: usize) -> Vec<usize> {
        let (nx, ny) = (self.blocks_x(), self.blocks_y());
        let rows = rows.max(1);
        let mut out = Vec::with_capacity(nx * ny);
        for top in (0..ny).step_by(rows) {
            let bottom = (top + rows).min(ny);
            for bx in 0..nx {
                for by in top..bottom {
                    out.push(by * nx + bx);
                }
            }
        }
        out
    }

    /// Ventanas en orden fila-mayor.
    pub fn iter(&self) -> impl Iterator<Item = Window> + '_ {
        (0..self.len()).filter_map(|i| self.window_at(i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_order_is_a_permutation() {
        for (w, h) in [(1, 1), (5000, 3000), (1024, 1536), (600, 2000)] {
            let g = ChunkGrid::new(w, h, 512, 512).unwrap_or_else(|_| unreachable!());
            for rows in [0, 1, 2, 3] {
                let mut o = g.strip_order(rows);
                if rows <= 1 {
                    assert_eq!(o, (0..g.len()).collect::<Vec<_>>());
                }
                o.sort_unstable();
                assert_eq!(o, (0..g.len()).collect::<Vec<_>>());
            }
        }
        let g = ChunkGrid::new(1536, 1024, 512, 512).unwrap_or_else(|_| unreachable!());
        assert_eq!(g.strip_order(2), vec![0, 3, 1, 4, 2, 5]);
    }

    #[test]
    fn covers_raster_exactly_once() {
        for (w, h, bw, bh) in [
            (1, 1, 1, 1),
            (10, 7, 3, 4),
            (1024, 1024, 512, 512),
            (5, 5, 8, 8),
        ] {
            let g = ChunkGrid::new(w, h, bw, bh).unwrap_or_else(|_| unreachable!());
            let mut seen = vec![0u8; w * h];
            for win in g.iter() {
                for r in win.row..win.row + win.height {
                    for c in win.col..win.col + win.width {
                        seen[r * w + c] += 1;
                    }
                }
            }
            assert!(seen.iter().all(|&v| v == 1), "{w}×{h} con bloque {bw}×{bh}");
            assert_eq!(g.iter().count(), g.len());
        }
    }

    #[test]
    fn rejects_empty() {
        assert!(ChunkGrid::new(0, 1, 1, 1).is_err());
        assert!(ChunkGrid::new(1, 1, 0, 1).is_err());
    }
}
