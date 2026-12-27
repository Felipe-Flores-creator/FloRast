// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Polígonos en coordenadas de píxel de un ráster y su rasterizado por
//! bloques.
//!
//! Regla: un píxel pertenece a un polígono si **su centro** está dentro
//! (par-impar entre todos los anillos del elemento). Es la regla por
//! defecto de `gdal_rasterize` y de las estadísticas zonales de QGIS. Un
//! centro exactamente sobre un borde se resuelve como en `gdal_rasterize`
//! (`llrasterize.cpp`): en filas, intervalo `[arriba, abajo)`; en columnas,
//! `(izquierda, derecha]`. Así dos polígonos vecinos sin huecos ni solapes
//! se reparten cada píxel exactamente una vez.
//!
//! Los vértices se transforman del CRS de la capa al del ráster con
//! `proj-core` (como QGIS, sin densificar los lados).

use florast_core::{FloRastError, RasterSpec, Result, Window};
use florast_warp::CrsTransform;

use crate::geojson::Layer;

/// Lado de un anillo en coordenadas de píxel (columna, fila continuas).
type Edge = [f64; 4];

#[derive(Debug, Clone)]
struct Shape {
    edges: Vec<Edge>,
    /// Píxeles cuyo centro puede caer dentro (recortado al ráster).
    bounds: Option<Window>,
}

/// Polígonos de una capa llevados a la grilla de un ráster.
#[derive(Debug, Clone)]
pub struct PixelShapes {
    shapes: Vec<Shape>,
    width: usize,
    height: usize,
}

/// Inversa de la georreferencia: (x, y) → (columna, fila) continuas.
fn inverse(t: &[f64; 6]) -> Result<impl Fn(f64, f64) -> (f64, f64) + use<>> {
    let det = t[1] * t[5] - t[2] * t[4];
    if !(det.is_finite() && det != 0.0) {
        return Err(FloRastError::InvalidInput(
            "el ráster no tiene una georreferencia invertible".into(),
        ));
    }
    let t = *t;
    Ok(move |x: f64, y: f64| {
        let (dx, dy) = (x - t[0], y - t[3]);
        ((t[5] * dx - t[2] * dy) / det, (t[1] * dy - t[4] * dx) / det)
    })
}

/// Primera fila `i` con `i + 0.5 ≥ v` (centro sobre o debajo de `v`).
fn first_center(v: f64) -> f64 {
    (v - 0.5).ceil()
}

/// Primera columna `i` con `i + 0.5 > v` (centro estrictamente a la derecha
/// de `v`), como `floor(x + 0.5)` en `gdal_rasterize`.
fn col_after(v: f64) -> f64 {
    (v + 0.5).floor()
}

impl PixelShapes {
    /// Transforma los polígonos de `layer` a la grilla de `spec`.
    pub fn new(layer: &Layer, spec: &RasterSpec) -> Result<Self> {
        let t = CrsTransform::new(layer.crs, spec.crs)?;
        let to_px = inverse(&spec.transform.0)?;
        let (width, height) = (spec.width, spec.height);
        let mut shapes = Vec::with_capacity(layer.features.len());
        let mut pts = Vec::new();
        for (i, f) in layer.features.iter().enumerate() {
            let mut edges = Vec::new();
            let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            for ring in &f.rings {
                pts.clear();
                pts.extend_from_slice(ring);
                t.apply(&mut pts);
                for p in pts.iter_mut() {
                    if p.0.is_nan() {
                        return Err(FloRastError::InvalidInput(format!(
                            "elemento {i}: un vértice no se puede transformar al CRS del ráster ({:?})",
                            spec.crs
                        )));
                    }
                    *p = to_px(p.0, p.1);
                    x0 = x0.min(p.0);
                    x1 = x1.max(p.0);
                    y0 = y0.min(p.1);
                    y1 = y1.max(p.1);
                }
                for k in 0..pts.len() {
                    let a = pts[k];
                    let b = pts[(k + 1) % pts.len()];
                    // Los lados horizontales nunca cruzan el centro de una fila
                    // con la regla semiabierta: no hace falta guardarlos.
                    if a.1 != b.1 {
                        edges.push([a.0, a.1, b.0, b.1]);
                    }
                }
            }
            let bounds = if edges.is_empty() {
                None
            } else {
                let c0 = col_after(x0).max(0.0);
                let c1 = col_after(x1).min(width as f64);
                let r0 = first_center(y0).max(0.0);
                let r1 = first_center(y1).min(height as f64);
                (c1 > c0 && r1 > r0).then(|| {
                    Window::new(
                        c0 as usize,
                        r0 as usize,
                        (c1 - c0) as usize,
                        (r1 - r0) as usize,
                    )
                })
            };
            shapes.push(Shape { edges, bounds });
        }
        Ok(Self {
            shapes,
            width,
            height,
        })
    }

    /// Número de polígonos (uno por elemento de la capa).
    pub fn len(&self) -> usize {
        self.shapes.len()
    }

    /// `true` si no hay elementos.
    pub fn is_empty(&self) -> bool {
        self.shapes.is_empty()
    }

    /// Ventana de píxeles que puede tocar el elemento `i` (`None` si no toca
    /// el ráster).
    pub fn bounds(&self, i: usize) -> Option<Window> {
        self.shapes.get(i).and_then(|s| s.bounds)
    }

    /// Ventana que cubre todos los elementos que tocan el ráster.
    pub fn union_bounds(&self) -> Option<Window> {
        let mut acc: Option<(usize, usize, usize, usize)> = None;
        for b in self.shapes.iter().filter_map(|s| s.bounds) {
            let (c1, r1) = (b.col + b.width, b.row + b.height);
            acc = Some(match acc {
                None => (b.col, b.row, c1, r1),
                Some((a0, b0, a1, b1)) => (a0.min(b.col), b0.min(b.row), a1.max(c1), b1.max(r1)),
            });
        }
        acc.map(|(c0, r0, c1, r1)| Window::new(c0, r0, c1 - c0, r1 - r0))
    }

    /// Los mismos polígonos vistos desde la subventana `w` del ráster.
    pub fn crop(&self, w: Window) -> Self {
        let shapes = self
            .shapes
            .iter()
            .map(|s| Shape {
                edges: s
                    .edges
                    .iter()
                    .map(|e| {
                        let (dc, dr) = (w.col as f64, w.row as f64);
                        [e[0] - dc, e[1] - dr, e[2] - dc, e[3] - dr]
                    })
                    .collect(),
                bounds: s
                    .bounds
                    .and_then(|b| b.intersect(&w))
                    .map(|b| Window::new(b.col - w.col, b.row - w.row, b.width, b.height)),
            })
            .collect();
        Self {
            shapes,
            width: w.width,
            height: w.height,
        }
    }

    /// Mayor número de lados de un elemento.
    pub fn max_edges(&self) -> usize {
        self.shapes.iter().map(|s| s.edges.len()).max().unwrap_or(0)
    }

    /// Memoria de las geometrías transformadas (bytes).
    pub fn bytes(&self) -> u64 {
        self.shapes
            .iter()
            .map(|s| 48 + 32 * s.edges.capacity() as u64)
            .sum()
    }

    /// Elementos cuya ventana toca `w`.
    pub fn touching(&self, w: Window) -> impl Iterator<Item = usize> + '_ {
        self.shapes
            .iter()
            .enumerate()
            .filter(move |(_, s)| s.bounds.and_then(|b| b.intersect(&w)).is_some())
            .map(|(i, _)| i)
    }

    /// Recorre los tramos de píxeles del elemento `i` dentro de `window`:
    /// llama a `f(fila, col_inicio, col_fin)` (relativos a `window`, fin
    /// exclusivo), fila por fila y de izquierda a derecha. `scratch` se
    /// reutiliza entre llamadas para no reservar memoria por bloque.
    pub fn spans(
        &self,
        i: usize,
        window: Window,
        scratch: &mut Scratch,
        mut f: impl FnMut(usize, usize, usize),
    ) {
        let Some(shape) = self.shapes.get(i) else {
            return;
        };
        let Some(iw) = shape.bounds.and_then(|b| b.intersect(&window)) else {
            return;
        };
        let ylo = iw.row as f64 + 0.5;
        let yhi = (iw.row + iw.height) as f64 - 0.5;
        scratch.active.clear();
        scratch.active.extend(
            shape
                .edges
                .iter()
                .filter(|e| e[1].min(e[3]) <= yhi && e[1].max(e[3]) > ylo),
        );
        let (cmin, cmax) = (iw.col as f64, (iw.col + iw.width) as f64);
        for r in iw.row..iw.row + iw.height {
            let y = r as f64 + 0.5;
            scratch.xs.clear();
            for e in &scratch.active {
                let [x0, y0, x1, y1] = *e;
                if (y0 <= y && y < y1) || (y1 <= y && y < y0) {
                    scratch.xs.push(x0 + (y - y0) * (x1 - x0) / (y1 - y0));
                }
            }
            scratch.xs.sort_by(f64::total_cmp);
            for p in scratch.xs.as_chunks::<2>().0 {
                let c0 = col_after(p[0]).max(cmin);
                let c1 = col_after(p[1]).min(cmax);
                if c1 > c0 {
                    f(
                        r - window.row,
                        c0 as usize - window.col,
                        c1 as usize - window.col,
                    );
                }
            }
        }
    }

    /// Ancho y alto del ráster.
    pub fn raster_size(&self) -> (usize, usize) {
        (self.width, self.height)
    }
}

/// Memoria de trabajo reutilizable para [`PixelShapes::spans`].
#[derive(Debug, Default)]
pub struct Scratch {
    active: Vec<Edge>,
    xs: Vec<f64>,
}

impl Scratch {
    /// Cota de su memoria para elementos de hasta `edges` lados (bytes).
    pub fn cost(edges: usize) -> u64 {
        // `active` (32 B por lado) y los cruces de una fila (8 B por lado).
        40 * edges as u64 + 256
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic, clippy::needless_range_loop)]
    use super::*;
    use florast_core::{Affine, Crs, DType};

    fn spec(w: usize, h: usize) -> RasterSpec {
        // Píxeles de 1×1 con origen (0, h): la fila 0 está arriba.
        RasterSpec::new(
            w,
            h,
            1,
            DType::F32,
            Affine::north_up(0.0, h as f64, 1.0, 1.0),
            Crs::Epsg(32719),
        )
        .unwrap()
    }

    fn layer(rings: Vec<Vec<(f64, f64)>>) -> Layer {
        Layer {
            crs: Crs::Epsg(32719),
            features: vec![crate::Feature {
                id: None,
                properties: Default::default(),
                rings,
            }],
        }
    }

    fn mask(s: &PixelShapes, i: usize, w: Window) -> Vec<Vec<u8>> {
        let mut m = vec![vec![0u8; w.width]; w.height];
        let mut sc = Scratch::default();
        s.spans(i, w, &mut sc, |r, c0, c1| {
            for v in &mut m[r][c0..c1] {
                *v += 1;
            }
        });
        m
    }

    /// Referencia directa: centro del píxel `(r, c)` dentro (par-impar por
    /// rayos, con los empates de `gdal_rasterize`). `rings` en coordenadas
    /// del mapa de `spec(_, h)`.
    fn inside(rings: &[Vec<(f64, f64)>], h: usize, r: usize, c: usize) -> bool {
        let (x, y) = (c as f64 + 0.5, r as f64 + 0.5);
        let mut inn = false;
        for ring in rings {
            let px: Vec<(f64, f64)> = ring.iter().map(|p| (p.0, h as f64 - p.1)).collect();
            for k in 0..px.len() {
                let (a, b) = (px[k], px[(k + 1) % px.len()]);
                if (a.1 <= y && y < b.1) || (b.1 <= y && y < a.1) {
                    let xi = a.0 + (y - a.1) * (b.0 - a.0) / (b.1 - a.1);
                    if x > xi {
                        inn = !inn;
                    }
                }
            }
        }
        inn
    }

    #[test]
    fn square_with_hole() {
        // Cuadrado de 2..8 con agujero 4..6 (coordenadas del mapa; y hacia arriba).
        let sq = vec![(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0)];
        let hole = vec![(4.0, 4.0), (6.0, 4.0), (6.0, 6.0), (4.0, 6.0)];
        let s = PixelShapes::new(&layer(vec![sq, hole]), &spec(10, 10)).unwrap();
        assert_eq!(s.bounds(0), Some(Window::new(2, 2, 6, 6)));
        let m = mask(&s, 0, Window::new(0, 0, 10, 10));
        let n: usize = m.iter().flatten().map(|&v| v as usize).sum();
        assert_eq!(n, 36 - 4);
        assert_eq!(m[5][5], 0);
        assert_eq!(m[2][2], 1);
        assert_eq!(m[1][2], 0);
    }

    #[test]
    fn neighbours_share_every_pixel_once() {
        // Dos triángulos que parten un rectángulo por la diagonal.
        let a = vec![(0.3, 0.2), (9.7, 0.2), (9.7, 7.9)];
        let b = vec![(0.3, 0.2), (9.7, 7.9), (0.3, 7.9)];
        let l = Layer {
            crs: Crs::Epsg(32719),
            features: [a, b]
                .into_iter()
                .map(|r| crate::Feature {
                    id: None,
                    properties: Default::default(),
                    rings: vec![r],
                })
                .collect(),
        };
        let s = PixelShapes::new(&l, &spec(10, 10)).unwrap();
        let w = Window::new(0, 0, 10, 10);
        let (ma, mb) = (mask(&s, 0, w), mask(&s, 1, w));
        let rect = vec![vec![(0.3, 0.2), (9.7, 0.2), (9.7, 7.9), (0.3, 7.9)]];
        for r in 0..10 {
            for c in 0..10 {
                let want = inside(&rect, 10, r, c) as u8;
                assert_eq!(ma[r][c] + mb[r][c], want, "({r}, {c})");
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(64))]
        /// Igual a la prueba directa del centro de cada píxel, con cualquier
        /// polígono (incluso autointersectado) y cualquier partición en bloques.
        #[test]
        fn matches_point_in_polygon(
            pts in proptest::collection::vec((-3.0f64..23.0, -3.0f64..23.0), 3..12),
            bw in 1usize..9, bh in 1usize..9,
        ) {
            let s = PixelShapes::new(&layer(vec![pts.clone()]), &spec(20, 20)).unwrap();
            let rings = vec![pts];
            let mut got = vec![vec![0u8; 20]; 20];
            let mut sc = Scratch::default();
            for by in (0..20).step_by(bh) {
                for bx in (0..20).step_by(bw) {
                    let w = Window::new(bx, by, bw.min(20 - bx), bh.min(20 - by));
                    s.spans(0, w, &mut sc, |r, c0, c1| {
                        for c in c0..c1 { got[w.row + r][w.col + c] += 1; }
                    });
                }
            }
            for r in 0..20 {
                for c in 0..20 {
                    let want = inside(&rings, 20, r, c) as u8;
                    proptest::prop_assert_eq!(got[r][c], want, "({}, {})", r, c);
                }
            }
        }
    }
}
