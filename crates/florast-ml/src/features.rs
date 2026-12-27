// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Variables de cada píxel para los modelos clásicos (Random Forest, SVM).
//!
//! Se calculan sobre los valores **originales** del ráster, y con la misma
//! función al entrenar y al aplicar:
//!
//! - las bandas;
//! - índices normalizados `(a − b) / (a + b)`, y exceso de verde
//!   `(2G − R − B) / (R + G + B)`; si el divisor es 0, el índice vale 0;
//! - texturas: media y desviación de una banda en un cuadrado de radio `r`.
//!   Los vecinos sin dato o fuera del ráster no cuentan.
//!
//! **Idéntico para cualquier partición en bloques.** Cada píxel suma sus
//! vecinos siempre en el mismo orden; no se usan sumas acumuladas, cuyo
//! redondeo dependería de dónde empieza el bloque.

use florast_core::{DType, FloRastError, RasterSpec, Result, Window};
use ndarray::{Array2, Array3, ArrayView3, Axis};
use serde::{Deserialize, Serialize};

/// Una variable. Las bandas se cuentan desde 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Feature {
    /// Valor de una banda.
    Band {
        /// Banda.
        band: usize,
    },
    /// `(a − b) / (a + b)`.
    Index {
        /// Primera banda.
        a: usize,
        /// Segunda banda.
        b: usize,
    },
    /// Exceso de verde: `(2G − R − B) / (R + G + B)`.
    ExcessGreen {
        /// Banda roja.
        red: usize,
        /// Banda verde.
        green: usize,
        /// Banda azul.
        blue: usize,
    },
    /// Media de una banda en un cuadrado de lado `2·radius + 1`.
    Mean {
        /// Banda.
        band: usize,
        /// Radio en píxeles.
        radius: usize,
    },
    /// Desviación estándar de una banda en el mismo cuadrado.
    Std {
        /// Banda.
        band: usize,
        /// Radio en píxeles.
        radius: usize,
    },
}

impl Feature {
    fn bands(&self) -> [usize; 3] {
        match *self {
            Feature::Band { band } | Feature::Mean { band, .. } | Feature::Std { band, .. } => {
                [band; 3]
            }
            Feature::Index { a, b } => [a, b, b],
            Feature::ExcessGreen { red, green, blue } => [red, green, blue],
        }
    }

    fn radius(&self) -> usize {
        match *self {
            Feature::Mean { radius, .. } | Feature::Std { radius, .. } => radius,
            _ => 0,
        }
    }

    /// Nombre corto, con las bandas contadas desde 1 (p. ej. `"b4"`,
    /// `"(b4-b3)/(b4+b3)"`, `"media_b1_r2"`).
    pub fn name(&self) -> String {
        match *self {
            Feature::Band { band } => format!("b{}", band + 1),
            Feature::Index { a, b } => format!("(b{0}-b{1})/(b{0}+b{1})", a + 1, b + 1),
            Feature::ExcessGreen { .. } => "exg".into(),
            Feature::Mean { band, radius } => format!("media_b{}_r{radius}", band + 1),
            Feature::Std { band, radius } => format!("desv_b{}_r{radius}", band + 1),
        }
    }
}

/// Cuándo un píxel no tiene dato.
///
/// Un valor no finito en cualquier banda siempre lo anula. Con el nodata
/// declarado depende del tipo del ráster:
///
/// - **sin signo** (`u8`, `u16`…): el nodata cae dentro de los valores
///   posibles (255 es también el blanco, 0 también una sombra), así que solo
///   cuenta si lo tienen **todas** las bandas;
/// - **con signo o decimal**: suele ser un valor imposible, como −9999, y
///   basta con que lo tenga **una** banda.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Missing {
    value: Option<f32>,
    any: bool,
}

impl Missing {
    /// La regla que corresponde a `spec`.
    pub fn of(spec: &RasterSpec) -> Self {
        Self {
            value: spec.nodata.map(|v| v as f32),
            any: !matches!(spec.dtype, DType::U8 | DType::U16 | DType::U32),
        }
    }

    fn at(&self, image: &ArrayView3<'_, f32>, r: usize, c: usize) -> bool {
        let bands = image.dim().0;
        let same = (0..bands)
            .filter(|&k| Some(image[[k, r, c]]) == self.value)
            .count();
        (if self.any { same > 0 } else { same == bands })
            || (0..bands).any(|k| !image[[k, r, c]].is_finite())
    }
}

/// Lista ordenada de variables para un ráster de `bands` bandas.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Raw")]
pub struct FeatureSet {
    bands: usize,
    list: Vec<Feature>,
}

/// Lo que se lee de un archivo, todavía sin revisar.
#[derive(Deserialize)]
struct Raw {
    bands: usize,
    list: Vec<Feature>,
}

impl TryFrom<Raw> for FeatureSet {
    type Error = FloRastError;

    fn try_from(r: Raw) -> Result<Self> {
        Self::new(r.bands, r.list)
    }
}

/// Radio máximo de las texturas.
const MAX_RADIUS: usize = 64;

/// Cuántos vecinos, su suma y la suma de sus cuadrados.
type Sums = [f64; 3];

fn add(a: &mut Sums, b: &Sums) {
    a.iter_mut().zip(b).for_each(|(x, y)| *x += y);
}

impl FeatureSet {
    /// Revisa y guarda la lista.
    pub fn new(bands: usize, list: Vec<Feature>) -> Result<Self> {
        let bad = |m: String| Err(FloRastError::InvalidInput(m));
        if bands == 0 || list.is_empty() {
            return bad("se necesita al menos una banda y una variable".into());
        }
        for (i, f) in list.iter().enumerate() {
            if f.bands().iter().any(|&b| b >= bands) {
                return bad(format!(
                    "la variable {} usa una banda que no existe: el ráster tiene {bands}",
                    f.name()
                ));
            }
            if matches!(f, Feature::Index { a, b } if a == b) {
                return bad(format!("el índice {} usa dos veces la misma banda", f.name()));
            }
            let texture = matches!(f, Feature::Mean { .. } | Feature::Std { .. });
            if texture && !(1..=MAX_RADIUS).contains(&f.radius()) {
                return bad(format!(
                    "el radio de una textura va de 1 a {MAX_RADIUS} píxeles (se pidió {})",
                    f.radius()
                ));
            }
            if list.get(..i).is_some_and(|l| l.contains(f)) {
                return bad(format!("la variable {} está repetida", f.name()));
            }
        }
        Ok(Self { bands, list })
    }

    /// Todas las bandas, más los índices y, por cada radio, la media y la
    /// desviación de cada banda. En `extra`, bandas contadas desde 0.
    pub fn standard(bands: usize, extra: &[Feature], radii: &[usize]) -> Result<Self> {
        let mut list: Vec<Feature> = (0..bands).map(|band| Feature::Band { band }).collect();
        list.extend_from_slice(extra);
        for &radius in radii {
            for band in 0..bands {
                list.push(Feature::Mean { band, radius });
                list.push(Feature::Std { band, radius });
            }
        }
        Self::new(bands, list)
    }

    /// Bandas del ráster de entrada.
    pub fn bands(&self) -> usize {
        self.bands
    }

    /// Las variables, en orden.
    pub fn list(&self) -> &[Feature] {
        &self.list
    }

    /// Número de variables.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    /// Siempre `false`: una lista vacía no se puede crear.
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Mayor radio de las texturas (0 si no hay).
    pub fn radius(&self) -> usize {
        self.list.iter().map(Feature::radius).max().unwrap_or(0)
    }

    /// Ventana que hay que leer para calcular `w` en un ráster de
    /// `width × height`: `w` más el radio, recortada al ráster.
    pub fn outer(&self, w: Window, width: usize, height: usize) -> Window {
        let r = self.radius();
        let (c0, r0) = (w.col.saturating_sub(r), w.row.saturating_sub(r));
        let c1 = (w.col + w.width + r).min(width);
        let r1 = (w.row + w.height + r).min(height);
        Window::new(c0, r0, c1.saturating_sub(c0), r1.saturating_sub(r0))
    }

    /// Memoria que usa [`FeatureSet::compute`] para `w`, con su resultado y
    /// sin la imagen de entrada (bytes, cota superior).
    pub fn cost(&self, w: Window, outer: Window) -> u64 {
        let sums = if self.radius() > 0 {
            size_of::<Sums>() * w.width * outer.height
        } else {
            0
        };
        (w.pixels() * self.len() * 4 + outer.pixels() + sums) as u64
    }

    /// Variables de los píxeles de `inner`, como `(filas, columnas,
    /// variables)`. Un píxel sin dato queda con todas en NaN; en los demás
    /// todas son finitas.
    ///
    /// `image` trae los valores originales de la ventana
    /// [`FeatureSet::outer`], e `inner` es la ventana pedida **relativa** a
    /// `image`.
    pub fn compute(
        &self,
        image: ArrayView3<'_, f32>,
        inner: Window,
        missing: Missing,
    ) -> Result<Array3<f32>> {
        let (bands, ih, iw) = image.dim();
        if bands != self.bands || inner.row + inner.height > ih || inner.col + inner.width > iw {
            return Err(FloRastError::internal(format!(
                "variables: imagen {bands}×{ih}×{iw}, ventana {inner:?}, {} bandas esperadas",
                self.bands
            )));
        }
        let gone = Array2::from_shape_fn((ih, iw), |(r, c)| missing.at(&image, r, c));
        let mut out = Array3::<f32>::zeros((inner.height, inner.width, self.len()));
        for (k, f) in self.list.iter().enumerate() {
            let mut layer = out.index_axis_mut(Axis(2), k);
            let v = |band: usize, r: usize, c: usize| image[[band, r + inner.row, c + inner.col]];
            match *f {
                Feature::Band { band } => {
                    layer
                        .indexed_iter_mut()
                        .for_each(|((r, c), o)| *o = v(band, r, c));
                }
                Feature::Index { a, b } => {
                    layer.indexed_iter_mut().for_each(|((r, c), o)| {
                        let (x, y) = (v(a, r, c), v(b, r, c));
                        *o = ratio(x - y, x + y);
                    });
                }
                Feature::ExcessGreen { red, green, blue } => {
                    layer.indexed_iter_mut().for_each(|((r, c), o)| {
                        let (x, y, z) = (v(red, r, c), v(green, r, c), v(blue, r, c));
                        *o = ratio(2.0 * y - x - z, x + y + z);
                    });
                }
                // Las dos salen de las mismas sumas: se calculan juntas.
                Feature::Mean { .. } | Feature::Std { .. } => {}
            }
        }
        let mut done: Vec<(usize, usize)> = Vec::new();
        for f in &self.list {
            let (Feature::Mean { band, radius } | Feature::Std { band, radius }) = *f else {
                continue;
            };
            if done.contains(&(band, radius)) {
                continue;
            }
            done.push((band, radius));
            let find = |x: Feature| self.list.iter().position(|f| *f == x);
            let mean = find(Feature::Mean { band, radius });
            let std = find(Feature::Std { band, radius });
            let sums = neighbours(&image, &gone, band, radius, inner);
            for ((r, c), &[n, s, q]) in sums.indexed_iter() {
                let m = s / n;
                if let Some(k) = mean {
                    out[[r, c, k]] = m as f32;
                }
                if let Some(k) = std {
                    out[[r, c, k]] = (q / n - m * m).max(0.0).sqrt() as f32;
                }
            }
        }
        for (r, mut row) in out.outer_iter_mut().enumerate() {
            for (c, mut px) in row.outer_iter_mut().enumerate() {
                if gone[[r + inner.row, c + inner.col]] || px.iter().any(|v| !v.is_finite()) {
                    px.fill(f32::NAN);
                }
            }
        }
        Ok(out)
    }
}

fn ratio(a: f32, b: f32) -> f32 {
    if b == 0.0 { 0.0 } else { a / b }
}

/// Sumas de los vecinos con dato de cada píxel de `inner`: primero a lo largo
/// de cada fila y luego de cada columna.
fn neighbours(
    image: &ArrayView3<'_, f32>,
    gone: &Array2<bool>,
    band: usize,
    radius: usize,
    inner: Window,
) -> Array2<Sums> {
    let (_, ih, iw) = image.dim();
    let around = |i: usize, len: usize| i.saturating_sub(radius)..(i + radius + 1).min(len);
    let rows = Array2::from_shape_fn((ih, inner.width), |(r, c)| {
        let mut s = [0.0; 3];
        for x in around(c + inner.col, iw) {
            if !gone[[r, x]] {
                let v = f64::from(image[[band, r, x]]);
                add(&mut s, &[1.0, v, v * v]);
            }
        }
        s
    });
    Array2::from_shape_fn((inner.height, inner.width), |(r, c)| {
        let mut s = [0.0; 3];
        for y in around(r + inner.row, ih) {
            add(&mut s, &rows[[y, c]]);
        }
        s
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use florast_core::{Affine, Crs};

    fn spec(dtype: DType, nodata: Option<f64>) -> RasterSpec {
        let t = Affine::north_up(0.0, 0.0, 1.0, 1.0);
        let mut s = RasterSpec::new(8, 8, 3, dtype, t, Crs::Epsg(32719)).unwrap();
        s.nodata = nodata;
        s
    }

    fn image(h: usize, w: usize) -> Array3<f32> {
        Array3::from_shape_fn((3, h, w), |(b, r, c)| {
            ((r * 31 + c * 17 + b * 7) % 101) as f32 + 0.1 * b as f32
        })
    }

    fn all() -> FeatureSet {
        let extra = [
            Feature::Index { a: 2, b: 0 },
            Feature::ExcessGreen {
                red: 0,
                green: 1,
                blue: 2,
            },
        ];
        FeatureSet::standard(3, &extra, &[1, 3]).unwrap()
    }

    #[test]
    fn values_match_the_definitions() {
        let (set, mut img) = (all(), image(9, 11));
        for b in 0..3 {
            img[[b, 4, 5]] = -1.0;
        }
        let m = Missing::of(&spec(DType::F32, Some(-1.0)));
        let full = Window::new(0, 0, 11, 9);
        let f = set.compute(img.view(), full, m).unwrap();
        assert_eq!(f.dim(), (9, 11, 3 + 2 + 2 * 3 * 2));
        assert!((0..set.len()).all(|k| f[[4, 5, k]].is_nan()));
        let k = |x| set.list().iter().position(|f| *f == x).unwrap();
        // Contra la definición, vecino por vecino, incluso en los bordes.
        for (r, c) in [(0, 0), (4, 4), (8, 10), (3, 6), (0, 7)] {
            for radius in [1usize, 3] {
                let mut v = Vec::new();
                for y in 0..9usize {
                    for x in 0..11usize {
                        let near = y.abs_diff(r) <= radius && x.abs_diff(c) <= radius;
                        if near && (y, x) != (4, 5) {
                            v.push(f64::from(img[[1, y, x]]));
                        }
                    }
                }
                let mean = v.iter().sum::<f64>() / v.len() as f64;
                let var = v.iter().map(|x| (x - mean).powi(2)).sum::<f64>() / v.len() as f64;
                let got = f[[r, c, k(Feature::Mean { band: 1, radius })]];
                assert!((f64::from(got) - mean).abs() < 1e-4, "{got} {mean}");
                let got = f[[r, c, k(Feature::Std { band: 1, radius })]];
                assert!((f64::from(got) - var.sqrt()).abs() < 1e-4);
            }
            let (x, y, z) = (img[[0, r, c]], img[[1, r, c]], img[[2, r, c]]);
            assert_eq!(f[[r, c, 0]], x);
            assert_eq!(f[[r, c, 3]], (z - x) / (z + x));
            assert_eq!(f[[r, c, 4]], (2.0 * y - x - z) / (x + y + z));
        }
    }

    #[test]
    fn identical_for_any_blocking() {
        let (set, mut img) = (all(), image(23, 19));
        img[[0, 7, 7]] = f32::NAN;
        let m = Missing::of(&spec(DType::F32, None));
        let whole = set
            .compute(img.view(), Window::new(0, 0, 19, 23), m)
            .unwrap();
        for (bw, bh) in [(5, 4), (19, 1), (1, 23), (8, 8)] {
            for r0 in (0..23).step_by(bh) {
                for c0 in (0..19).step_by(bw) {
                    let w = Window::new(c0, r0, bw.min(19 - c0), bh.min(23 - r0));
                    let o = set.outer(w, 19, 23);
                    let part = Array3::from_shape_fn((3, o.height, o.width), |(b, r, c)| {
                        img[[b, r + o.row, c + o.col]]
                    });
                    let inner = Window::new(w.col - o.col, w.row - o.row, w.width, w.height);
                    let f = set.compute(part.view(), inner, m).unwrap();
                    for ((r, c, k), v) in f.indexed_iter() {
                        assert_eq!(v.to_bits(), whole[[r + r0, c + c0, k]].to_bits());
                    }
                }
            }
        }
    }

    #[test]
    fn missing_depends_on_the_type() {
        let img = Array3::from_shape_vec(
            (3, 1, 3),
            vec![255.0, 255.0, 1.0, 9.0, 255.0, 2.0, 9.0, 255.0, 3.0],
        )
        .unwrap();
        let set = FeatureSet::standard(3, &[], &[]).unwrap();
        let gone = |dtype| {
            let m = Missing::of(&spec(dtype, Some(255.0)));
            let f = set.compute(img.view(), Window::new(0, 0, 3, 1), m).unwrap();
            [0, 1, 2].map(|c| f[[0, c, 0]].is_nan())
        };
        // En una foto, un rojo de 255 es un color; las tres en 255, sin dato.
        assert_eq!(gone(DType::U8), [false, true, false]);
        assert_eq!(gone(DType::F32), [true, true, false]);
    }

    #[test]
    fn zero_divisor_and_bad_lists() {
        let set = all();
        let m = Missing::of(&spec(DType::U8, None));
        let f = set
            .compute(Array3::zeros((3, 4, 4)).view(), Window::new(0, 0, 4, 4), m)
            .unwrap();
        assert!(f.iter().all(|v| *v == 0.0));
        let bad = |l: Vec<Feature>| FeatureSet::new(3, l).is_err();
        assert!(bad(vec![]));
        assert!(bad(vec![Feature::Band { band: 3 }]));
        assert!(bad(vec![Feature::Index { a: 1, b: 1 }]));
        assert!(bad(vec![Feature::Mean { band: 0, radius: 0 }]));
        assert!(bad(vec![Feature::Band { band: 0 }, Feature::Band { band: 0 }]));
        // Ida y vuelta por JSON, y un JSON inválido se rechaza al leerlo.
        let j = serde_json::to_string(&set).unwrap();
        assert_eq!(serde_json::from_str::<FeatureSet>(&j).unwrap(), set);
        let j = r#"{"bands":1,"list":[{"kind":"band","band":5}]}"#;
        assert!(serde_json::from_str::<FeatureSet>(j).is_err());
    }
}
