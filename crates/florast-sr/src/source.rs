// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Superresolución como fuente de bloques.
//!
//! Para cada bloque de salida se lee la ventana de origen que lo cubre más
//! un margen fijo, se corre la red y se corrige el resultado para que sea
//! coherente con la imagen original. El margen cubre todo lo que influye en
//! el bloque: el resultado no depende del tamaño de bloque ni del recorte.
//!
//! **Coherencia con el dato original.** El promedio de los píxeles finos que
//! caen en un píxel de Sentinel-2 es el valor de ese píxel (salvo redondeo, o
//! donde habría que dar reflectancia negativa). La red solo reparte el valor
//! medido: no puede cambiar los promedios de una zona.

use std::sync::Arc;

use florast_core::{
    Affine, BlockData, BlockSource, CancelToken, Combine, DType, Element, Fetched, FloRastError,
    RasterSpec, ReadCost, ReadPlan, Reservation, Result, ScaleOffset, SourceCtx, Window,
    fill_block, sequential_plan, with_block,
};
use futures::FutureExt;
use futures::future::{BoxFuture, try_join_all};
use ndarray::Array3;

use crate::net::{Map, Net, RADIUS};

/// Iteraciones suaves de la corrección; cada una usa un píxel más por lado.
const SMOOTH: usize = 2;
/// Pasadas con que se extienden los valores válidos sobre los sin dato.
const FILL: usize = 8;

/// Bandas de una misma grilla que entran a la red.
#[derive(Clone)]
pub struct Input {
    /// Fuente con todas las bandas.
    pub src: Arc<dyn BlockSource>,
    /// Banda de `src` de cada entrada.
    pub bands: Vec<usize>,
    /// Escala de cada entrada (número digital → reflectancia).
    pub scale: Vec<ScaleOffset>,
}

impl Input {
    /// Parte de `r` que está dentro del ráster (nunca vacía: fuera del
    /// ráster se repite el borde).
    fn read_window(&self, r: Rect) -> Window {
        let s = self.src.spec();
        let (c0, c1) = (clamp(r.c, s.width), clamp(r.c + r.w as i64 - 1, s.width));
        let (r0, r1) = (clamp(r.r, s.height), clamp(r.r + r.h as i64 - 1, s.height));
        Window::new(c0, r0, c1 - c0 + 1, r1 - r0 + 1)
    }

    /// Reflectancia en `r`, con NaN donde no hay dato.
    fn gather(&self, block: &BlockData, r: Rect) -> Result<Map> {
        fn go<T: Element>(a: &Array3<T>, inp: &Input, r: Rect) -> Result<Map> {
            let s = inp.src.spec();
            let win = inp.read_window(r);
            if (a.dim().1, a.dim().2) != (win.height, win.width) {
                return Err(FloRastError::internal("bloque de origen de otro tamaño"));
            }
            let mut m = Map::zeros(inp.bands.len(), r.h, r.w)?;
            for y in 0..r.h {
                let sy = clamp(r.r + y as i64, s.height) - win.row;
                for (k, (&b, so)) in inp.bands.iter().zip(&inp.scale).enumerate() {
                    for (x, d) in m.row_mut(k, y).iter_mut().enumerate() {
                        let sx = clamp(r.c + x as i64, s.width) - win.col;
                        let v = a[[b, sy, sx]].to_f64();
                        *d = if s.nodata == Some(v) || !v.is_finite() {
                            f32::NAN
                        } else {
                            (v * so.scale + so.offset) as f32
                        };
                    }
                }
            }
            Ok(m)
        }
        with_block!(block, a => go(a, self, r))
    }
}

/// Rectángulo que puede salirse del ráster.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Rect {
    r: i64,
    c: i64,
    h: usize,
    w: usize,
}

impl Rect {
    fn grow(self, n: usize) -> Self {
        Self {
            r: self.r - n as i64,
            c: self.c - n as i64,
            h: self.h + 2 * n,
            w: self.w + 2 * n,
        }
    }
    fn times(self, f: usize) -> Self {
        Self {
            r: self.r * f as i64,
            c: self.c * f as i64,
            h: self.h * f,
            w: self.w * f,
        }
    }
    fn pixels(self) -> u64 {
        (self.h * self.w) as u64
    }
}

fn clamp(v: i64, n: usize) -> usize {
    v.clamp(0, n as i64 - 1) as usize
}

/// Extiende los valores válidos [`FILL`] píxeles sobre los sin dato (media
/// de los vecinos válidos) y deja en 0 el resto. La red no acepta NaN.
fn fill(m: &mut Map) {
    if m.data.iter().all(|v| !v.is_nan()) {
        return;
    }
    for _ in 0..FILL {
        let old = m.clone();
        for r in 0..m.h {
            for c in 0..m.c {
                for x in 0..m.w {
                    if !old.row(c, r)[x].is_nan() {
                        continue;
                    }
                    let (mut n, mut sum) = (0u32, 0.0f32);
                    for y in r.saturating_sub(1)..(r + 2).min(m.h) {
                        for v in &old.row(c, y)[x.saturating_sub(1)..(x + 2).min(m.w)] {
                            if !v.is_nan() {
                                n += 1;
                                sum += v;
                            }
                        }
                    }
                    if n > 0 {
                        m.row_mut(c, r)[x] = sum / n as f32;
                    }
                }
            }
        }
    }
    for v in &mut m.data {
        if v.is_nan() {
            *v = 0.0;
        }
    }
}

/// Vecino y peso del subpíxel `sub` del píxel `i` (interpolación bilineal).
fn neighbor(i: usize, sub: usize, f: usize, n: usize) -> (usize, f32) {
    let t = (sub as f32 + 0.5) / f as f32 - 0.5;
    let j = if t < 0.0 {
        i.saturating_sub(1)
    } else {
        (i + 1).min(n - 1)
    };
    (j, t.abs())
}

/// Ajusta `fine` (`f` veces más fina que `coarse`) para que sus promedios
/// sean `coarse`: [`SMOOTH`] correcciones interpoladas, que no dejan marcas
/// de cuadrícula, y una final exacta. Válido a [`SMOOTH`] píxeles del borde.
fn make_consistent(fine: &mut Map, coarse: &Map, f: usize) -> Result<()> {
    let (h, w) = (coarse.h, coarse.w);
    let area = (f * f) as f32;
    let mut e = Map::zeros(coarse.c, h, w)?;
    for step in 0..=SMOOTH {
        // Diferencia entre el dato y el promedio actual.
        for r in 0..h {
            for c in 0..coarse.c {
                let d = e.row_mut(c, r);
                d.fill(0.0);
                for y in 0..f {
                    for (d, v) in d.iter_mut().zip(fine.row(c, r * f + y).chunks_exact(f)) {
                        *d += v.iter().sum::<f32>();
                    }
                }
                for (d, v) in d.iter_mut().zip(coarse.row(c, r)) {
                    *d = v - *d / area;
                }
            }
        }
        for r in 0..h * f {
            let (j, tr) = neighbor(r / f, r % f, f, h);
            for c in 0..coarse.c {
                let (a, b) = (e.row(c, r / f), e.row(c, j));
                for (x, v) in fine.row_mut(c, r).iter_mut().enumerate() {
                    *v += if step == SMOOTH {
                        a[x / f]
                    } else {
                        let (k, tc) = neighbor(x / f, x % f, f, w);
                        let mix = |q: &[f32]| q[x / f] * (1.0 - tc) + q[k] * tc;
                        mix(a) * (1.0 - tr) + mix(b) * tr
                    };
                }
            }
        }
    }
    Ok(())
}

/// Ampliación bilineal ×2 de `src` (que cubre `have`) sobre las primeras
/// bandas de `out` (que cubre `want`, en píxeles finos).
fn double(src: &Map, have: Rect, want: Rect, out: &mut Map) {
    let at = |p: i64, from: i64| {
        let k = p.div_euclid(2);
        let j = if p.rem_euclid(2) == 0 { k - 1 } else { k + 1 };
        ((k - from) as usize, (j - from) as usize)
    };
    for y in 0..want.h {
        let (r, rj) = at(want.r + y as i64, have.r);
        for c in 0..src.c {
            let (a, b) = (src.row(c, r), src.row(c, rj));
            for (x, d) in out.row_mut(c, y).iter_mut().enumerate() {
                let (k, kj) = at(want.c + x as i64, have.c);
                *d = 0.75 * (0.75 * a[k] + 0.25 * a[kj]) + 0.25 * (0.75 * b[k] + 0.25 * b[kj]);
            }
        }
    }
}

/// De dónde sale una banda de salida.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Band {
    /// Banda de la red.
    Net(usize),
    /// Entrada de 10 m, sin cambios.
    Copy(usize),
}

/// Orden de salida a 10 m: B02, B03, B04, B05, B06, B07, B08, B8A, B11, B12.
const ORDER_10M: [Band; 10] = [
    Band::Copy(0),
    Band::Copy(1),
    Band::Copy(2),
    Band::Net(0),
    Band::Net(1),
    Band::Net(2),
    Band::Copy(3),
    Band::Net(3),
    Band::Net(4),
    Band::Net(5),
];

struct Inner {
    net: Net,
    /// Bandas de 10 m.
    ten: Input,
    /// Bandas de 20 m (solo para el producto de 10 m).
    twenty: Option<Input>,
    /// Desplazamiento de la salida (columna, fila), en píxeles de la grilla
    /// que se afina.
    origin: (usize, usize),
    spec: RasterSpec,
    order: Vec<Band>,
    _memory: Option<Reservation>,
}

/// Ráster superresuelto. Cada bloque se calcula al leerlo.
pub struct SuperResolved(Arc<Inner>);

fn invalid(m: impl Into<String>) -> FloRastError {
    FloRastError::InvalidInput(m.into())
}

/// Especificación de salida: `like` recortada a `area` y `f` veces más fina.
fn refined(like: &RasterSpec, area: Window, f: usize, scale: Vec<ScaleOffset>) -> RasterSpec {
    let t = like.transform.for_window(&area).0;
    let k = f as f64;
    RasterSpec {
        width: area.width * f,
        height: area.height * f,
        bands: scale.len(),
        nodata: match like.nodata {
            None if like.dtype.is_float() => Some(f64::NAN),
            n => n,
        },
        transform: Affine([t[0], t[1] / k, t[2] / k, t[3], t[4] / k, t[5] / k]),
        scale_offset: scale,
        ..like.clone()
    }
}

impl SuperResolved {
    /// 10 m → 2,5 m. `ten` trae rojo, verde, azul e infrarrojo cercano (B04,
    /// B03, B02, B08); `area` es la parte que se procesa, en píxeles de 10 m.
    pub fn to_2m5(ten: Input, area: Window, memory: Option<Reservation>) -> Result<Self> {
        let spec = refined(ten.src.spec(), area, 4, ten.scale.clone());
        Self::build(Inner {
            net: Net::rgbn_x4()?,
            ten,
            twenty: None,
            origin: (area.col, area.row),
            spec,
            order: (0..4).map(Band::Net).collect(),
            _memory: memory,
        })
    }

    /// 10 m → 5 m, con las mismas entradas que [`SuperResolved::to_2m5`].
    pub fn to_5m(ten: Input, area: Window, memory: Option<Reservation>) -> Result<Self> {
        let spec = refined(ten.src.spec(), area, 2, ten.scale.clone());
        Self::build(Inner {
            net: Net::rgbn_x2()?,
            ten,
            twenty: None,
            origin: (area.col, area.row),
            spec,
            order: (0..4).map(Band::Net).collect(),
            _memory: memory,
        })
    }

    /// 20 m → 5 m, guiado por las bandas de 10 m: entrega solo B05, B06, B07,
    /// B8A, B11 y B12. Entradas como en [`SuperResolved::to_10m`].
    pub fn rswir_to_5m(
        ten: Input,
        twenty: Input,
        area: Window,
        memory: Option<Reservation>,
    ) -> Result<Self> {
        let order = (0..6).map(Band::Net).collect();
        Self::guided(Net::rswir_x4()?, order, ten, twenty, area, memory)
    }

    /// 20 m → 10 m. `ten`: B02, B03, B04, B08; `twenty`: B05, B06, B07, B8A,
    /// B11, B12; `area`, en píxeles de 20 m. Entrega las diez bandas en
    /// orden; las cuatro de 10 m van sin cambios.
    pub fn to_10m(
        ten: Input,
        twenty: Input,
        area: Window,
        memory: Option<Reservation>,
    ) -> Result<Self> {
        let order = ORDER_10M.to_vec();
        Self::guided(Net::rswir_x2()?, order, ten, twenty, area, memory)
    }

    /// Bandas de 20 m afinadas con la guía de las de 10 m.
    fn guided(
        net: Net,
        order: Vec<Band>,
        ten: Input,
        twenty: Input,
        area: Window,
        memory: Option<Reservation>,
    ) -> Result<Self> {
        let (a, b) = (ten.src.spec(), twenty.src.spec());
        let (ta, tb) = (a.transform.0, b.transform.0);
        let close = |x: f64, y: f64| (x - y).abs() < 1e-3 * ta[1].abs();
        if a.crs != b.crs
            || (a.width, a.height) != (2 * b.width, 2 * b.height)
            || !(close(ta[0], tb[0]) && close(ta[3], tb[3]) && close(2.0 * ta[1], tb[1]))
        {
            return Err(invalid(format!(
                "las bandas de 10 m ({}×{}) y de 20 m ({}×{}) no calzan: deben ser de la misma \
                 escena y cubrir exactamente la misma zona",
                a.width, a.height, b.width, b.height
            )));
        }
        if a.dtype != b.dtype || a.nodata.map(f64::to_bits) != b.nodata.map(f64::to_bits) {
            return Err(invalid(format!(
                "las bandas de 10 m ({:?}, sin dato {:?}) y de 20 m ({:?}, sin dato {:?}) deben \
                 tener el mismo tipo y valor sin dato",
                a.dtype, a.nodata, b.dtype, b.nodata
            )));
        }
        let scale = order
            .iter()
            .filter_map(|o| match o {
                Band::Net(i) => twenty.scale.get(*i),
                Band::Copy(i) => ten.scale.get(*i),
            })
            .copied()
            .collect();
        let spec = refined(b, area, 2 * net.scale(), scale);
        Self::build(Inner {
            net,
            ten,
            twenty: Some(twenty),
            origin: (area.col, area.row),
            spec,
            order,
            _memory: memory,
        })
    }

    fn build(i: Inner) -> Result<Self> {
        let base = i.twenty.as_ref().unwrap_or(&i.ten).src.spec();
        let f = i.factor();
        let (w, h) = (i.spec.width / f, i.spec.height / f);
        if w == 0 || h == 0 || i.origin.0 + w > base.width || i.origin.1 + h > base.height {
            return Err(invalid("la zona pedida no cabe en la imagen"));
        }
        let mut count = 0;
        for x in std::iter::once(&i.ten).chain(&i.twenty) {
            count += x.bands.len();
            let exist = x.bands.iter().all(|b| *b < x.src.spec().bands);
            if !exist || x.bands.len() != x.scale.len() {
                return Err(invalid("bandas de entrada que no existen en el archivo"));
            }
            let good =
                |s: &ScaleOffset| s.scale.is_finite() && s.scale != 0.0 && s.offset.is_finite();
            if !x.scale.iter().all(good) {
                return Err(invalid(
                    "la escala y el desplazamiento deben ser finitos, y la escala distinta de 0",
                ));
            }
        }
        if count != i.net.inputs() {
            return Err(invalid(format!(
                "se esperaban {} bandas y hay {count}",
                i.net.inputs()
            )));
        }
        i.spec.validate()?;
        Ok(Self(Arc::new(i)))
    }
}

/// Zonas que intervienen en un bloque de salida.
#[derive(Debug, Clone, Copy)]
struct Zones {
    /// Píxeles a afinar, con el margen de la corrección.
    core: Rect,
    /// Entrada de la red (siempre en la grilla de 10 m).
    net: Rect,
    /// Lectura de 10 m.
    ten: Rect,
    /// Lectura de 20 m.
    twenty: Rect,
}

/// Margen de `core` en la entrada de 20 m antes del relleno: medio radio de
/// la red más el vecino de la interpolación.
const COARSE: usize = RADIUS / 2 + 1;

impl Inner {
    /// Cuántas veces se afina.
    fn factor(&self) -> usize {
        let guided = if self.twenty.is_some() { 2 } else { 1 };
        guided * self.net.scale()
    }

    fn zones(&self, w: Window) -> Zones {
        let f = self.factor();
        let (c0, r0) = (w.col / f, w.row / f);
        let core = Rect {
            r: (r0 + self.origin.1) as i64,
            c: (c0 + self.origin.0) as i64,
            h: (w.row + w.height).div_ceil(f) - r0,
            w: (w.col + w.width).div_ceil(f) - c0,
        }
        .grow(SMOOTH);
        let net = if self.twenty.is_some() {
            core.times(2)
        } else {
            core
        }
        .grow(RADIUS);
        Zones {
            core,
            net,
            ten: net.grow(FILL),
            twenty: core.grow(COARSE + FILL),
        }
    }

    /// Memoria temporal del cálculo de un bloque.
    fn scratch(&self, z: &Zones) -> u64 {
        let f = self.factor() as u64;
        let bands = |i: &Input| i.bands.len() as u64;
        // Lectura en reflectancia, su copia al rellenar y sus recortes.
        let mut px = 2 * z.ten.pixels() * bands(&self.ten);
        if let Some(t) = &self.twenty {
            px += 2 * z.twenty.pixels() * bands(t);
        }
        px += z.net.pixels() * self.net.inputs() as u64;
        // Resultado, datos originales (con y sin relleno) y diferencias.
        px += z.core.pixels() * self.net.outputs() as u64 * (f * f + 3);
        4 * px + self.net.scratch_bytes()
    }

    /// Corre la red: devuelve el resultado, el dato original con NaN y el
    /// mismo relleno, los tres sobre `z.core`; `None` si no hay ningún dato.
    fn infer(
        &self,
        z: &Zones,
        blocks: &[BlockData],
        cancel: &CancelToken,
    ) -> Result<Option<(Map, Map, Map)>> {
        let missing = || FloRastError::internal("falta un bloque de origen");
        let mut ten = self
            .ten
            .gather(blocks.first().ok_or_else(missing)?, z.ten)?;
        let (ch, cw) = (z.core.h, z.core.w);
        let Some(t) = &self.twenty else {
            let k = FILL + RADIUS;
            let raw = ten.crop(k, k, ch, cw)?;
            if raw.data.iter().all(|v| v.is_nan()) {
                return Ok(None);
            }
            fill(&mut ten);
            let x = ten.crop(FILL, FILL, z.net.h, z.net.w)?;
            drop(ten);
            let fine = self.net.run(&x, cancel)?;
            let coarse = x.crop(RADIUS, RADIUS, ch, cw)?;
            return Ok(Some((fine, raw, coarse)));
        };
        let mut tw = t.gather(blocks.get(1).ok_or_else(missing)?, z.twenty)?;
        let k = FILL + COARSE;
        let raw = tw.crop(k, k, ch, cw)?;
        if raw.data.iter().all(|v| v.is_nan()) {
            return Ok(None);
        }
        fill(&mut tw);
        fill(&mut ten);
        let mut x = Map::zeros(self.net.inputs(), z.net.h, z.net.w)?;
        double(&tw, z.twenty, z.net, &mut x);
        for r in 0..x.h {
            for c in 0..ten.c {
                let src = &ten.row(c, r + FILL)[FILL..FILL + z.net.w];
                x.row_mut(tw.c + c, r).copy_from_slice(src);
            }
        }
        drop(ten);
        let coarse = tw.crop(k, k, ch, cw)?;
        drop(tw);
        Ok(Some((self.net.run(&x, cancel)?, raw, coarse)))
    }

    fn compute(&self, w: Window, blocks: &[BlockData], cancel: &CancelToken) -> Result<BlockData> {
        let z = self.zones(w);
        let f = self.factor();
        let nd = self.spec.nodata.unwrap_or(f64::NAN);
        let mut out = fill_block(&self.spec, w, nd)?;

        // Bandas que se entregan sin cambios.
        let read = self.ten.read_window(z.ten);
        let shift = (
            w.row + self.origin.1 * f - read.row,
            w.col + self.origin.0 * f - read.col,
        );
        for (b, o) in self.order.iter().enumerate() {
            if let (Band::Copy(i), Some(src)) = (o, blocks.first()) {
                copy_band(&mut out, b, src, self.ten.bands[*i], shift);
            }
        }

        let Some((mut fine, raw, coarse)) = self.infer(&z, blocks, cancel)? else {
            return Ok(out);
        };
        cancel.check()?;
        make_consistent(&mut fine, &coarse, f)?;
        cancel.check()?;

        // Del bloque de salida a los mapas, que parten en `core`.
        let top = w.row % f + SMOOTH * f;
        let left = w.col % f + SMOOTH * f;
        let float = self.spec.dtype.is_float();
        let (lo, hi) = limits(self.spec.dtype);
        for (b, (o, so)) in self.order.iter().zip(&self.spec.scale_offset).enumerate() {
            let Band::Net(i) = *o else { continue };
            let value = |r: usize, c: usize| {
                let (r, c) = (r + top, c + left);
                if raw.row(i, r / f)[c / f].is_nan() {
                    return nd;
                }
                let v = (f64::from(fine.row(i, r)[c].max(0.0)) - so.offset) / so.scale;
                if float {
                    return v;
                }
                // Un dato válido nunca se escribe como «sin dato».
                let v = v.round().clamp(lo, hi);
                if v != nd {
                    v
                } else if v < hi {
                    v + 1.0
                } else {
                    v - 1.0
                }
            };
            with_block!(&mut out, a => put_band(a, b, value));
        }
        Ok(out)
    }
}

/// Rango de un tipo (infinito para los flotantes).
fn limits(t: DType) -> (f64, f64) {
    match t {
        DType::U8 => (0.0, f64::from(u8::MAX)),
        DType::U16 => (0.0, f64::from(u16::MAX)),
        DType::I16 => (f64::from(i16::MIN), f64::from(i16::MAX)),
        DType::U32 => (0.0, f64::from(u32::MAX)),
        DType::I32 => (f64::from(i32::MIN), f64::from(i32::MAX)),
        DType::F32 | DType::F64 => (f64::NEG_INFINITY, f64::INFINITY),
    }
}

fn put_band<T: Element>(a: &mut Array3<T>, band: usize, f: impl Fn(usize, usize) -> f64) {
    for ((r, c), v) in a.index_axis_mut(ndarray::Axis(0), band).indexed_iter_mut() {
        *v = T::from_f64(f(r, c));
    }
}

/// Copia una banda de 10 m sin tocar sus valores.
fn copy_band(
    out: &mut BlockData,
    band: usize,
    src: &BlockData,
    from: usize,
    (row, col): (usize, usize),
) {
    with_block!(src, s => {
        let value = |r: usize, c: usize| s[[from, r + row, c + col]].to_f64();
        with_block!(&mut *out, a => put_band(a, band, value));
    });
}

/// Las diez bandas a 5 m, en el orden de 10 m: junta las de
/// [`SuperResolved::to_5m`] y las de [`SuperResolved::rswir_to_5m`], que se
/// calculan una después de la otra para no sumar su memoria.
pub struct AllBands5m {
    members: Vec<Arc<dyn BlockSource>>,
    spec: RasterSpec,
}

/// Posición en la salida de cada banda de los dos miembros.
const PLACES_5M: [&[usize]; 2] = [&[2, 1, 0, 6], &[3, 4, 5, 7, 8, 9]];

impl AllBands5m {
    /// `rgbn` y `rswir` deben cubrir la misma zona.
    pub fn new(rgbn: SuperResolved, rswir: SuperResolved) -> Result<Self> {
        let (a, b) = (rgbn.spec(), rswir.spec());
        if !a.same_grid(b) || a.dtype != b.dtype || (a.bands, b.bands) != (4, 6) {
            return Err(invalid("las bandas de 5 m no cubren la misma zona"));
        }
        let mut spec = a.clone();
        spec.bands = 10;
        spec.scale_offset = vec![ScaleOffset::default(); 10];
        for (places, s) in PLACES_5M.iter().zip([a, b]) {
            for (p, so) in places.iter().zip(&s.scale_offset) {
                spec.scale_offset[*p] = *so;
            }
        }
        Ok(Self {
            members: vec![Arc::new(rgbn), Arc::new(rswir)],
            spec,
        })
    }
}

struct Places;

impl Combine for Places {
    fn init(&self, spec: &RasterSpec, window: Window) -> Result<BlockData> {
        fill_block(spec, window, spec.nodata.unwrap_or(f64::NAN))
    }
    fn add(&self, acc: &mut BlockData, member: usize, block: &BlockData) -> Result<()> {
        let places = PLACES_5M
            .get(member)
            .ok_or_else(|| FloRastError::internal("miembro de más a 5 m"))?;
        for (i, p) in places.iter().enumerate() {
            copy_band(acc, *p, block, i, (0, 0));
        }
        Ok(())
    }
}

impl BlockSource for AllBands5m {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }
    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        sequential_plan(&self.members, &self.spec, window, ctx, Arc::new(Places))
    }
}

impl BlockSource for SuperResolved {
    fn spec(&self) -> &RasterSpec {
        &self.0.spec
    }

    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        let s = &self.0;
        let z = s.zones(window);
        let mut plans = vec![s.ten.src.plan(s.ten.read_window(z.ten), ctx)?];
        if let Some(t) = &s.twenty {
            plans.push(t.src.plan(t.read_window(z.twenty), ctx)?);
        }
        let out = (window.pixels() * s.spec.bands * s.spec.dtype.size_bytes()) as u64;
        let mut cost = ReadCost {
            load: 0,
            decoded: out + s.scratch(&z),
        };
        for p in &plans {
            cost.load += p.cost().load;
            cost.decoded += p.cost().decoded;
        }
        Ok(Box::new(Plan {
            inner: Arc::clone(s),
            window,
            plans,
            cost,
        }))
    }
}

struct Plan {
    inner: Arc<Inner>,
    window: Window,
    plans: Vec<Box<dyn ReadPlan>>,
    cost: ReadCost,
}

impl ReadPlan for Plan {
    fn cost(&self) -> ReadCost {
        self.cost
    }

    fn start(
        self: Box<Self>,
        mut load: Reservation,
    ) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        let Plan {
            inner,
            window,
            plans,
            ..
        } = *self;
        let starts: Result<Vec<_>> = plans
            .into_iter()
            .map(|p| {
                let part = load.split(p.cost().load)?;
                Ok(p.start(part))
            })
            .collect();
        async move {
            let parts = try_join_all(starts?).await?;
            Ok(Box::new(Ready {
                inner,
                window,
                parts,
            }) as Box<dyn Fetched>)
        }
        .boxed()
    }
}

struct Ready {
    inner: Arc<Inner>,
    window: Window,
    parts: Vec<Box<dyn Fetched>>,
}

impl Fetched for Ready {
    fn decode(self: Box<Self>, cancel: &CancelToken) -> Result<BlockData> {
        let blocks = self
            .parts
            .into_iter()
            .map(|p| p.decode(cancel))
            .collect::<Result<Vec<_>>>()?;
        self.inner.compute(self.window, &blocks, cancel)
    }
}
