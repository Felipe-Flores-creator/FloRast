// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Etiquetas: polígonos de un GeoJSON, con su clase, en la grilla de un
//! ráster. Sirven para cualquier herramienta de etiquetado que exporte
//! GeoJSON (QGIS, CVAT, Label Studio…).
//!
//! - **Máscara** de un chip: `u8` con 0 = fondo y `1..=n` = clase. Usa el
//!   rasterizador de `florast-vector` (regla del centro del píxel, como
//!   `gdal_rasterize`); si dos polígonos se pisan, gana el que viene después
//!   en el archivo (el mismo orden de quemado de `gdal_rasterize`).
//! - **Cajas** de un chip: el rectángulo de píxeles de cada polígono,
//!   recortado al chip. Se descartan las cajas de las que queda visible menos
//!   de una fracción (`min_visible`) de su área, para no enseñar al modelo
//!   objetos cortados en el borde.

use florast_core::{FloRastError, RasterSpec, Result, Window};
use florast_vector::pixel::Scratch;
use florast_vector::{Layer, PixelShapes};
use ndarray::Array2;
use serde_json::Value;

/// Caja de un objeto en coordenadas de píxel del chip (bordes de píxel:
/// `x0 ≤ x < x1`, `y0 ≤ y < y1`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoxLabel {
    /// Columna izquierda.
    pub x0: f32,
    /// Fila superior.
    pub y0: f32,
    /// Columna derecha (exclusiva).
    pub x1: f32,
    /// Fila inferior (exclusiva).
    pub y1: f32,
    /// Clase (`1..=n`).
    pub class: u8,
}

/// Polígonos etiquetados en la grilla de un ráster.
#[derive(Debug, Clone)]
pub struct Labels {
    shapes: PixelShapes,
    class: Vec<u8>,
    names: Vec<String>,
}

/// Texto de un atributo (cadena o número).
fn value_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// Valor del atributo de clase `property` de cada elemento, en orden del
/// archivo. Es un error que a alguno le falte.
pub fn class_values(layer: &Layer, property: &str) -> Result<Vec<String>> {
    layer
        .features
        .iter()
        .enumerate()
        .map(|(i, f)| {
            f.properties
                .get(property)
                .and_then(value_text)
                .ok_or_else(|| {
                    FloRastError::InvalidInput(format!(
                        "elemento {i}: no tiene el atributo de clase '{property}' \
                         (o no es texto ni número)"
                    ))
                })
        })
        .collect()
}

impl Labels {
    /// Lleva `layer` a la grilla de `spec`.
    ///
    /// - Sin `property`, todos los polígonos son de una sola clase
    ///   (`"objeto"`).
    /// - Con `property`, la clase es el valor de ese atributo. Si se da
    ///   `classes`, ese es el orden (clase 1 = primera) y un valor que no esté
    ///   en la lista es un error; si no, las clases son los valores distintos
    ///   en orden alfabético.
    pub fn new(
        layer: &Layer,
        spec: &RasterSpec,
        property: Option<&str>,
        classes: Option<&[String]>,
    ) -> Result<Self> {
        let shapes = PixelShapes::new(layer, spec)?;
        let Some(prop) = property else {
            return Ok(Self {
                class: vec![1; shapes.len()],
                shapes,
                names: vec!["objeto".into()],
            });
        };
        let values = class_values(layer, prop)?;
        let names = match classes {
            Some(c) => c.to_vec(),
            None => {
                let mut n = values.clone();
                n.sort();
                n.dedup();
                n
            }
        };
        if names.is_empty() || names.len() > 255 {
            return Err(FloRastError::InvalidInput(format!(
                "se admiten de 1 a 255 clases; hay {}",
                names.len()
            )));
        }
        let class = values
            .iter()
            .enumerate()
            .map(|(i, v)| {
                names
                    .iter()
                    .position(|n| n == v)
                    .map(|k| (k + 1) as u8)
                    .ok_or_else(|| {
                        FloRastError::InvalidInput(format!(
                            "elemento {i}: la clase '{v}' no está en la lista de clases"
                        ))
                    })
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            shapes,
            class,
            names,
        })
    }

    /// Nombres de las clases (clase `k` = `names()[k - 1]`).
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Número de polígonos.
    pub fn len(&self) -> usize {
        self.class.len()
    }

    /// `true` si no hay polígonos.
    pub fn is_empty(&self) -> bool {
        self.class.is_empty()
    }

    /// `true` si algún polígono toca `w`.
    pub fn touches(&self, w: Window) -> bool {
        self.shapes.touching(w).next().is_some()
    }

    /// Memoria aproximada de las etiquetas (bytes).
    pub fn bytes(&self) -> u64 {
        self.shapes.bytes() + self.class.len() as u64 + 64
    }

    /// Máscara de clases del chip `w` (filas × columnas).
    pub fn mask(&self, w: Window) -> Array2<u8> {
        let mut m = Array2::<u8>::zeros((w.height, w.width));
        let mut scratch = Scratch::default();
        for i in self.shapes.touching(w) {
            let k = self.class.get(i).copied().unwrap_or(0);
            self.shapes.spans(i, w, &mut scratch, |r, c0, c1| {
                if let Some(s) = m
                    .row_mut(r)
                    .into_slice_memory_order()
                    .and_then(|row| row.get_mut(c0..c1))
                {
                    s.fill(k);
                }
            });
        }
        m
    }

    /// Clase (`1..=n`) del polígono `i`, o 0 si no existe.
    pub fn class_of(&self, i: usize) -> u8 {
        self.class.get(i).copied().unwrap_or(0)
    }

    /// Como [`Labels::mask`], pero con el número del polígono más 1 (0 =
    /// ninguno), para saber de cuál viene cada píxel.
    pub fn ids(&self, w: Window) -> Array2<u32> {
        let mut m = Array2::<u32>::zeros((w.height, w.width));
        let mut scratch = Scratch::default();
        for i in self.shapes.touching(w) {
            self.shapes.spans(i, w, &mut scratch, |r, c0, c1| {
                if let Some(s) = m
                    .row_mut(r)
                    .into_slice_memory_order()
                    .and_then(|row| row.get_mut(c0..c1))
                {
                    s.fill(i as u32 + 1);
                }
            });
        }
        m
    }

    /// Píxeles que cubre cada polígono dentro del ráster.
    pub fn pixel_counts(&self) -> Vec<u64> {
        let mut scratch = Scratch::default();
        (0..self.shapes.len())
            .map(|i| {
                let mut n = 0;
                if let Some(w) = self.shapes.bounds(i) {
                    self.shapes
                        .spans(i, w, &mut scratch, |_, c0, c1| n += (c1 - c0) as u64);
                }
                n
            })
            .collect()
    }

    /// Cajas del chip `w`, en orden del archivo. Se guarda una caja si su
    /// parte dentro del chip es al menos `min_visible` (0 a 1) de su área.
    pub fn boxes(&self, w: Window, min_visible: f64) -> Vec<BoxLabel> {
        self.shapes
            .touching(w)
            .filter_map(|i| {
                let full = self.shapes.bounds(i)?;
                let vis = full.intersect(&w)?;
                if (vis.pixels() as f64) < min_visible * full.pixels() as f64 {
                    return None;
                }
                Some(BoxLabel {
                    x0: (vis.col - w.col) as f32,
                    y0: (vis.row - w.row) as f32,
                    x1: (vis.col + vis.width - w.col) as f32,
                    y1: (vis.row + vis.height - w.row) as f32,
                    class: self.class.get(i).copied().unwrap_or(0),
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use florast_core::{Affine, Crs, DType};

    fn spec() -> RasterSpec {
        // 20×20 píxeles de 1 m, origen (0, 20): fila 0 arriba.
        RasterSpec::new(
            20,
            20,
            3,
            DType::U8,
            Affine::north_up(0.0, 20.0, 1.0, 1.0),
            Crs::Epsg(32719),
        )
        .unwrap()
    }

    /// Cuadrado en coordenadas de mapa [x0, x1) × [y0, y1).
    fn square(x0: f64, y0: f64, x1: f64, y1: f64, class: &str) -> String {
        format!(
            r#"{{"type":"Feature","properties":{{"clase":"{class}"}},"geometry":{{"type":"Polygon",
            "coordinates":[[[{x0},{y0}],[{x1},{y0}],[{x1},{y1}],[{x0},{y1}],[{x0},{y0}]]]}}}}"#
        )
    }

    fn layer(features: &[String]) -> Layer {
        Layer::parse(&format!(
            r#"{{"type":"FeatureCollection","crs":{{"type":"name","properties":{{"name":"EPSG:32719"}}}},
            "features":[{}]}}"#,
            features.join(",")
        ))
        .unwrap()
    }

    #[test]
    fn mask_and_boxes_match_pixels() {
        // Pino en columnas 2..6, filas 4..8 (y de 12 a 16); maleza en 10..12 × 0..2.
        let l = layer(&[
            square(2.0, 12.0, 6.0, 16.0, "pino"),
            square(10.0, 18.0, 12.0, 20.0, "maleza"),
        ]);
        let lab = Labels::new(&l, &spec(), Some("clase"), None).unwrap();
        assert_eq!(lab.names(), ["maleza", "pino"]);
        let w = Window::new(0, 0, 16, 16);
        let m = lab.mask(w);
        assert_eq!(m.iter().filter(|&&v| v == 2).count(), 16);
        assert_eq!(m.iter().filter(|&&v| v == 1).count(), 4);
        assert_eq!(m[[4, 2]], 2);
        assert_eq!(m[[3, 2]], 0);
        let b = lab.boxes(w, 1.0);
        assert_eq!(b.len(), 2);
        assert_eq!(
            b[0],
            BoxLabel {
                x0: 2.0,
                y0: 4.0,
                x1: 6.0,
                y1: 8.0,
                class: 2
            }
        );
    }

    #[test]
    fn cut_boxes_are_dropped_below_min_visible() {
        let l = layer(&[square(2.0, 12.0, 6.0, 16.0, "pino")]);
        let lab = Labels::new(&l, &spec(), None, None).unwrap();
        // Chip que deja ver la mitad izquierda (columnas 2..4 de 2..6).
        let w = Window::new(0, 0, 4, 10);
        assert_eq!(lab.boxes(w, 0.5).len(), 1);
        assert_eq!(lab.boxes(w, 0.6).len(), 0);
        assert_eq!(lab.boxes(w, 0.5)[0].x1, 4.0);
    }

    #[test]
    fn later_polygons_win_and_unknown_classes_fail() {
        let l = layer(&[
            square(0.0, 10.0, 10.0, 20.0, "a"),
            square(5.0, 15.0, 10.0, 20.0, "b"),
        ]);
        let lab = Labels::new(&l, &spec(), Some("clase"), None).unwrap();
        let m = lab.mask(Window::new(0, 0, 10, 10));
        assert_eq!(m[[0, 9]], 2);
        assert_eq!(m[[9, 0]], 1);
        let only_a = vec!["a".to_string()];
        assert!(Labels::new(&l, &spec(), Some("clase"), Some(&only_a)).is_err());
        assert!(Labels::new(&l, &spec(), Some("otra"), None).is_err());
    }
}
