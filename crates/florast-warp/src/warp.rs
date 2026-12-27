// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Reproyección por bloque de salida.
//!
//! [`Warp`] presenta una fuente en otra grilla (otro CRS, resolución u
//! origen). Por cada bloque de salida:
//!
//! 1. **Plan** (hilo coordinador, sin E/S): transforma puntos del perímetro
//!    del bloque al origen y lee solo la ventana de origen que cubren, más un
//!    margen para el kernel de remuestreo. Si el bloque no toca la fuente, no
//!    lee nada.
//! 2. **Decodificación** (pool de cómputo): calcula la posición en el origen
//!    de cada píxel de salida con una malla exacta cada `paso` píxeles
//!    interpolada bilinealmente. El error se mide en el centro de cada celda
//!    y, si supera [`MAX_ERROR_PX`], la malla se densifica hasta el píxel.
//!    Después remuestrea.
//!
//! Convenciones (las de GDAL): el centro del píxel `(c, r)` está en
//! `(c + 0,5, r + 0,5)`. Un píxel de salida cuyo punto cae fuera del ráster
//! de origen queda sin dato. El vecino más cercano toma el píxel que contiene
//! el punto. Bilineal y cúbico (Keys, `a = −0,5`) ignoran los vecinos sin dato o
//! fuera del ráster y renormalizan los pesos. El cúbico usa el bilineal si
//! falta alguno de sus 16 vecinos. Los tipos enteros se redondean al más
//! cercano; un valor válido que coincide con el nodata se desplaza en 1 (como
//! `gdalwarp`).

use std::sync::Arc;

use florast_core::{
    Affine, BlockData, BlockSource, CancelToken, DType, Element, Fetched, FloRastError, RasterSpec,
    ReadCost, ReadPlan, Reservation, Result, SourceCtx, Window, with_block,
};
use futures::FutureExt;
use futures::future::BoxFuture;
use ndarray::Array3;

use crate::crs::CrsTransform;
use crate::grid::Grid;

/// Error máximo admitido de la posición aproximada, en píxeles de origen
/// (el valor por defecto de `gdalwarp -et`).
pub const MAX_ERROR_PX: f64 = 0.125;

/// Paso inicial de la malla exacta.
const LATTICE_STEP: usize = 16;

/// Puntos del perímetro entre consultas de la ventana de origen.
const EDGE_STEP: usize = 16;

/// Método de remuestreo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resampling {
    /// Vecino más cercano (clases, máscaras como SCL).
    Nearest,
    /// Bilineal (2×2).
    Bilinear,
    /// Convolución cúbica (4×4, Keys `a = −0,5`).
    Cubic,
}

impl Resampling {
    fn radius(self) -> usize {
        match self {
            Self::Nearest => 0,
            Self::Bilinear => 1,
            Self::Cubic => 2,
        }
    }
}

/// Opciones de [`Warp::with_options`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WarpOptions {
    /// Remuestreo.
    pub resampling: Resampling,
    /// Valor sin dato de la salida (`None`: el de la fuente). Con él, fuentes
    /// con sin dato distintos, o sin ninguno, quedan comparables.
    pub nodata: Option<f64>,
    /// Banda alfa de la fuente (desde 0): donde vale 0 no hay dato.
    pub alpha: Option<usize>,
}

struct Core {
    spec: RasterSpec,
    /// Sin dato de la fuente (el de la salida está en `spec`).
    src_nodata: Option<f64>,
    alpha: Option<usize>,
    /// Destino → origen.
    to_src: CrsTransform,
    tgt: Affine,
    /// Origen (orientado al norte): `col = (x − x0) / dx`, `fila = (y − y0) / dy`.
    src_inv: (f64, f64, f64, f64),
    src_size: (usize, usize),
    resampling: Resampling,
    /// Ventana de la grilla de salida que puede tocar la fuente.
    footprint: Option<Window>,
}

impl Core {
    /// Posición en píxeles de origen del punto de salida `(col, fila)`
    /// (coordenadas continuas de píxel de salida).
    fn map(&self, pts: &mut [(f64, f64)]) {
        let t = self.tgt.0;
        for p in pts.iter_mut() {
            let (c, r) = *p;
            *p = (t[0] + c * t[1] + r * t[2], t[3] + c * t[4] + r * t[5]);
        }
        self.to_src.apply(pts);
        let (x0, dx, y0, dy) = self.src_inv;
        for p in pts.iter_mut() {
            *p = ((p.0 - x0) / dx, (p.1 - y0) / dy);
        }
    }
}

/// Una fuente vista en otra grilla.
pub struct Warp {
    src: Arc<dyn BlockSource>,
    core: Arc<Core>,
}

impl Warp {
    /// Presenta `src` en `grid` con `resampling`. El origen debe estar
    /// orientado al norte y tener CRS.
    pub fn new(src: Arc<dyn BlockSource>, grid: &Grid, resampling: Resampling) -> Result<Self> {
        Self::with_options(
            src,
            grid,
            WarpOptions {
                resampling,
                nodata: None,
                alpha: None,
            },
        )
    }

    /// Como [`Warp::new`], con sin dato de salida y canal alfa.
    pub fn with_options(src: Arc<dyn BlockSource>, grid: &Grid, opts: WarpOptions) -> Result<Self> {
        let s = src.spec();
        if opts.alpha.is_some_and(|b| b >= s.bands) {
            return Err(FloRastError::InvalidInput("banda alfa inexistente".into()));
        }
        if !s.transform.is_north_up() {
            return Err(FloRastError::Unsupported {
                what: "reproyectar una fuente con rotación".into(),
                suggestion: "use una fuente orientada al norte".into(),
            });
        }
        let st = s.transform.0;
        let src_inv = (st[0], st[1], st[3], st[5]);
        let to_src = CrsTransform::new(grid.crs, s.crs)?;
        let mut spec = grid.spec_like(s);
        spec.nodata = opts.nodata.or(s.nodata);
        let mut core = Core {
            spec,
            src_nodata: s.nodata,
            alpha: opts.alpha,
            to_src,
            tgt: grid.transform,
            src_inv,
            src_size: (s.width, s.height),
            resampling: opts.resampling,
            footprint: None,
        };
        core.footprint = footprint(&core, s, grid)?;
        Ok(Self {
            src,
            core: Arc::new(core),
        })
    }

    /// Ventana de la grilla de salida que cubre la fuente (`None` si no la toca).
    pub fn footprint(&self) -> Option<Window> {
        self.core.footprint
    }
}

/// Ventana de salida que cubre el origen: su borde transformado a la grilla
/// de salida, con 2 píxeles de margen.
fn footprint(core: &Core, s: &RasterSpec, grid: &Grid) -> Result<Option<Window>> {
    let back = CrsTransform::new(s.crs, grid.crs)?;
    let (w, h) = (s.width as f64, s.height as f64);
    let n = 128;
    let mut pts = Vec::with_capacity(4 * n);
    for i in 0..n {
        let f = i as f64 / (n - 1) as f64;
        pts.extend([(f * w, 0.0), (f * w, h), (0.0, f * h), (w, f * h)]);
    }
    let st = s.transform.0;
    for p in pts.iter_mut() {
        *p = (st[0] + p.0 * st[1], st[3] + p.1 * st[5]);
    }
    back.apply(&mut pts);
    let gt = core.tgt.0;
    let (mut c0, mut r0, mut c1, mut r1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &(x, y) in pts.iter().filter(|p| p.0.is_finite()) {
        let (c, r) = ((x - gt[0]) / gt[1], (y - gt[3]) / gt[5]);
        c0 = c0.min(c);
        c1 = c1.max(c);
        r0 = r0.min(r);
        r1 = r1.max(r);
    }
    if c0 > c1 {
        return Ok(None);
    }
    let clamp = |v: f64, max: usize| v.clamp(0.0, max as f64) as usize;
    let (a, b) = (
        clamp(c0.floor() - 2.0, grid.width),
        clamp(c1.ceil() + 2.0, grid.width),
    );
    let (c, d) = (
        clamp(r0.floor() - 2.0, grid.height),
        clamp(r1.ceil() + 2.0, grid.height),
    );
    Ok((b > a && d > c).then(|| Window::new(a, c, b - a, d - c)))
}

impl BlockSource for Warp {
    fn spec(&self) -> &RasterSpec {
        &self.core.spec
    }

    fn may_touch(&self, window: Window) -> bool {
        self.core
            .footprint
            .is_some_and(|f| f.intersect(&window).is_some())
    }

    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        let core = &self.core;
        let out_bytes = (window.pixels() * core.spec.bands * core.spec.dtype.size_bytes()) as u64;
        let empty = || -> Result<Box<dyn ReadPlan>> {
            Ok(Box::new(WarpPlan {
                inner: None,
                swin: Window::new(0, 0, 0, 0),
                window,
                core: Arc::clone(&self.core),
                out_bytes,
            }))
        };
        if core.footprint.and_then(|f| f.intersect(&window)).is_none() {
            return empty();
        }
        // Perímetro del bloque (centros de píxel).
        let mut pts = Vec::new();
        let (c0, r0) = (window.col as f64 + 0.5, window.row as f64 + 0.5);
        let (cl, rl) = (
            c0 + (window.width - 1) as f64,
            r0 + (window.height - 1) as f64,
        );
        let steps = |n: usize| (0..n).step_by(EDGE_STEP).chain(std::iter::once(n - 1));
        for i in steps(window.width) {
            pts.extend([(c0 + i as f64, r0), (c0 + i as f64, rl)]);
        }
        for i in steps(window.height) {
            pts.extend([(c0, r0 + i as f64), (cl, r0 + i as f64)]);
        }
        core.map(&mut pts);
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(x, y) in pts.iter().filter(|p| p.0.is_finite()) {
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
        }
        if x0 > x1 {
            return empty();
        }
        // Margen: kernel + 2 píxeles (error de la malla y curvatura interior).
        let m = (core.resampling.radius() + 2) as f64;
        let (sw, sh) = core.src_size;
        let clamp = |v: f64, max: usize| v.clamp(0.0, max as f64) as usize;
        let (a, b) = (clamp(x0.floor() - m, sw), clamp(x1.ceil() + m, sw));
        let (c, d) = (clamp(y0.floor() - m, sh), clamp(y1.ceil() + m, sh));
        if b <= a || d <= c {
            return empty();
        }
        let swin = Window::new(a, c, b - a, d - c);
        let inner = self.src.plan(swin, ctx)?;
        Ok(Box::new(WarpPlan {
            inner: Some(inner),
            swin,
            window,
            core: Arc::clone(&self.core),
            out_bytes,
        }))
    }
}

struct WarpPlan {
    inner: Option<Box<dyn ReadPlan>>,
    swin: Window,
    window: Window,
    core: Arc<Core>,
    out_bytes: u64,
}

impl ReadPlan for WarpPlan {
    fn cost(&self) -> ReadCost {
        let c = self.inner.as_ref().map(|p| p.cost()).unwrap_or_default();
        // Bloque de origen y bloque remuestreado vivos a la vez, más la malla.
        // Malla (un nodo cada 16 px) y dos filas de posiciones.
        let lattice = (self.window.width / 16 + 2) * (self.window.height / 16 + 2) * 17
            + self.window.width * 48;
        ReadCost {
            load: c.load,
            decoded: c.decoded + self.out_bytes + lattice as u64,
        }
    }

    fn start(self: Box<Self>, load: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        let WarpPlan {
            inner,
            swin,
            window,
            core,
            ..
        } = *self;
        match inner {
            None => futures::future::ready(Ok(Box::new(WarpFetched {
                fetched: None,
                swin,
                window,
                core,
            }) as Box<dyn Fetched>))
            .boxed(),
            Some(p) => p
                .start(load)
                .map(move |r| {
                    r.map(|f| {
                        Box::new(WarpFetched {
                            fetched: Some(f),
                            swin,
                            window,
                            core,
                        }) as Box<dyn Fetched>
                    })
                })
                .boxed(),
        }
    }
}

struct WarpFetched {
    fetched: Option<Box<dyn Fetched>>,
    swin: Window,
    window: Window,
    core: Arc<Core>,
}

impl Fetched for WarpFetched {
    fn decode(self: Box<Self>, cancel: &CancelToken) -> Result<BlockData> {
        let core = &self.core;
        let (bands, dtype, nodata) = (core.spec.bands, core.spec.dtype, core.spec.nodata);
        let w = self.window;
        let Some(f) = self.fetched else {
            return filled(dtype, bands, w, nodata);
        };
        let src = f.decode(cancel)?;
        cancel.check()?;
        let coords = Coords::new(core, w, cancel)?;
        with_block!(&src, a => resample(a, self.swin, core, &coords, w, cancel))
    }
}

fn filled(dtype: DType, bands: usize, w: Window, nodata: Option<f64>) -> Result<BlockData> {
    let nd = nodata.unwrap_or(0.0);
    fn f<T: Element>(b: usize, w: Window, nd: f64) -> Result<BlockData> {
        BlockData::try_filled::<T>(b, w.height, w.width, T::from_f64(nd))
    }
    match dtype {
        DType::U8 => f::<u8>(bands, w, nd),
        DType::U16 => f::<u16>(bands, w, nd),
        DType::I16 => f::<i16>(bands, w, nd),
        DType::U32 => f::<u32>(bands, w, nd),
        DType::I32 => f::<i32>(bands, w, nd),
        DType::F32 => f::<f32>(bands, w, if nodata.is_none() { f64::NAN } else { nd }),
        DType::F64 => f::<f64>(bands, w, if nodata.is_none() { f64::NAN } else { nd }),
    }
}

/// Posiciones de origen de los píxeles de un bloque, fila a fila.
///
/// La malla exacta está anclada a la grilla de salida (nodos en múltiplos de
/// [`LATTICE_STEP`]), no al bloque: cada celda se aproxima o se calcula
/// exacta según su propio error, medido en su centro. Así la posición de un
/// píxel no depende del tamaño ni del origen del bloque, y el resultado es
/// el mismo con cualquier división en bloques. Solo se guardan los nodos y
/// las celdas exactas; las posiciones se generan por fila (memoria
/// `O(nodos + ancho)`, no `O(píxeles)`).
struct Coords<'a> {
    core: &'a Core,
    w: Window,
    /// Malla: primer nodo (k0, l0) y nodos por fila.
    k0: usize,
    l0: usize,
    nk: usize,
    nodes: Vec<(f64, f64)>,
    exact: Vec<bool>,
    /// Celdas calculadas exactas por superar el error / celdas del bloque.
    exact_cells: usize,
    cells: usize,
}

impl<'a> Coords<'a> {
    fn new(core: &'a Core, w: Window, cancel: &CancelToken) -> Result<Self> {
        let mut me = Self {
            core,
            w,
            k0: 0,
            l0: 0,
            nk: 0,
            nodes: Vec::new(),
            exact: Vec::new(),
            exact_cells: 0,
            cells: 0,
        };
        if core.to_src.is_identity() {
            // Afín → afín: barato y exacto, se calcula por fila.
            return Ok(me);
        }
        let s = LATTICE_STEP;
        let (k0, k1) = (w.col / s, (w.col + w.width - 1) / s + 1);
        let (l0, l1) = (w.row / s, (w.row + w.height - 1) / s + 1);
        let (nk, nl) = (k1 - k0 + 1, l1 - l0 + 1);
        let mut nodes = Vec::with_capacity(nk * nl);
        for l in l0..=l1 {
            nodes.extend((k0..=k1).map(|k| centre(k * s, l * s)));
        }
        core.map(&mut nodes);
        let (ck, cl) = (nk - 1, nl - 1);
        let mut mids = Vec::with_capacity(ck * cl);
        for l in l0..l1 {
            mids.extend((k0..k1).map(|k| centre(k * s + s / 2, l * s + s / 2)));
        }
        core.map(&mut mids);
        cancel.check()?;
        me.k0 = k0;
        me.l0 = l0;
        me.nk = nk;
        me.nodes = nodes;
        me.exact = vec![false; ck * cl];
        for i in 0..cl {
            for j in 0..ck {
                let (x, y) = mids[i * ck + j];
                let (ix, iy) = me.interp(i, j, 0.5, 0.5);
                let ok = x.is_finite()
                    && ix.is_finite()
                    && (ix - x).abs() <= MAX_ERROR_PX
                    && (iy - y).abs() <= MAX_ERROR_PX;
                me.exact[i * ck + j] = !ok;
            }
        }
        me.exact_cells = me.exact.iter().filter(|&&e| e).count();
        me.cells = ck * cl;
        Ok(me)
    }

    fn interp(&self, i: usize, j: usize, fy: f64, fx: f64) -> (f64, f64) {
        let nk = self.nk;
        let n = |i: usize, j: usize| self.nodes[i * nk + j];
        let (p00, p01, p10, p11) = (n(i, j), n(i, j + 1), n(i + 1, j), n(i + 1, j + 1));
        let lerp = |a: f64, b: f64, t: f64| a + (b - a) * t;
        (
            lerp(lerp(p00.0, p01.0, fx), lerp(p10.0, p11.0, fx), fy),
            lerp(lerp(p00.1, p01.1, fx), lerp(p10.1, p11.1, fx), fy),
        )
    }

    /// Posiciones de la fila `r` del bloque en `out` (se reemplaza).
    fn row(&self, r: usize, out: &mut Vec<(f64, f64)>, todo: &mut Vec<usize>) {
        let w = self.w;
        let ar = w.row + r;
        out.clear();
        if self.core.to_src.is_identity() {
            out.extend((w.col..w.col + w.width).map(|c| centre(c, ar)));
            self.core.map(out);
            return;
        }
        let s = LATTICE_STEP;
        let ck = self.nk - 1;
        let i = ar / s - self.l0;
        let fy = (ar % s) as f64 / s as f64;
        todo.clear();
        for c in w.col..w.col + w.width {
            let j = c / s - self.k0;
            if self.exact[i * ck + j] {
                todo.push(out.len());
                out.push(centre(c, ar));
            } else {
                out.push(self.interp(i, j, fy, (c % s) as f64 / s as f64));
            }
        }
        if !todo.is_empty() {
            let mut ex: Vec<(f64, f64)> = todo.iter().map(|&k| out[k]).collect();
            self.core.map(&mut ex);
            for (&k, p) in todo.iter().zip(ex) {
                out[k] = p;
            }
        }
    }
}

fn centre(c: usize, r: usize) -> (f64, f64) {
    (c as f64 + 0.5, r as f64 + 0.5)
}

/// Lector de píxeles de origen con nodata.
struct Src<'a, T: Element> {
    a: &'a Array3<T>,
    swin: Window,
    size: (usize, usize),
    nodata: Option<f64>,
    alpha: Option<usize>,
    /// Lecturas fuera de la ventana leída (debe quedar en 0).
    misses: std::cell::Cell<usize>,
}

impl<T: Element> Src<'_, T> {
    /// Valor de `(banda, col, fila)` absolutos; `None` fuera del ráster o sin dato.
    #[inline]
    fn get(&self, b: usize, c: i64, r: i64) -> Option<f64> {
        let (w, h) = self.size;
        if c < 0 || r < 0 || c as usize >= w || r as usize >= h {
            return None;
        }
        let (c, r) = (c as usize, r as usize);
        let sw = self.swin;
        if c < sw.col || r < sw.row || c >= sw.col + sw.width || r >= sw.row + sw.height {
            self.misses.set(self.misses.get() + 1);
            return None;
        }
        let (r, c) = (r - sw.row, c - sw.col);
        if let Some(k) = self.alpha
            && self.a[[k, r, c]].to_f64() == 0.0
        {
            return None;
        }
        // NaN nunca es un dato, aunque el sin dato declarado sea otro valor.
        let v = self.a[[b, r, c]].to_f64();
        (!v.is_nan() && self.nodata != Some(v)).then_some(v)
    }
}

fn bilinear<T: Element>(s: &Src<'_, T>, b: usize, x: f64, y: f64) -> Option<f64> {
    let (xc, yc) = (x - 0.5, y - 0.5);
    let (i, j) = (xc.floor(), yc.floor());
    let (fx, fy) = (xc - i, yc - j);
    let (i, j) = (i as i64, j as i64);
    let mut acc = 0.0;
    let mut wsum = 0.0;
    for (dj, wy) in [(0, 1.0 - fy), (1, fy)] {
        for (di, wx) in [(0, 1.0 - fx), (1, fx)] {
            let wgt = wx * wy;
            if wgt == 0.0 {
                continue;
            }
            if let Some(v) = s.get(b, i + di, j + dj) {
                acc += v * wgt;
                wsum += wgt;
            }
        }
    }
    (wsum > 1e-6).then(|| acc / wsum)
}

#[inline]
fn cubic_w(t: f64) -> [f64; 4] {
    // Keys, a = −0,5.
    [
        ((-0.5 * t + 1.0) * t - 0.5) * t,
        (1.5 * t - 2.5) * t * t + 1.0,
        ((-1.5 * t + 2.0) * t + 0.5) * t,
        (0.5 * t - 0.5) * t * t,
    ]
}

fn cubic<T: Element>(s: &Src<'_, T>, b: usize, x: f64, y: f64) -> Option<f64> {
    let (xc, yc) = (x - 0.5, y - 0.5);
    let (i, j) = (xc.floor(), yc.floor());
    let (wx, wy) = (cubic_w(xc - i), cubic_w(yc - j));
    let (i, j) = (i as i64, j as i64);
    let mut acc = 0.0;
    for (dj, &wyv) in wy.iter().enumerate() {
        let mut row = 0.0;
        for (di, &wxv) in wx.iter().enumerate() {
            let v = s.get(b, i - 1 + di as i64, j - 1 + dj as i64)?;
            row += v * wxv;
        }
        acc += row * wyv;
    }
    Some(acc)
}

fn resample<T: Element>(
    a: &Array3<T>,
    swin: Window,
    core: &Core,
    coords: &Coords<'_>,
    w: Window,
    cancel: &CancelToken,
) -> Result<BlockData> {
    let bands = core.spec.bands;
    let nodata = core.spec.nodata;
    let float = core.spec.dtype.is_float();
    let src = Src {
        a,
        swin,
        size: core.src_size,
        nodata: core.src_nodata,
        alpha: core.alpha,
        misses: std::cell::Cell::new(0),
    };
    let fill = match nodata {
        Some(nd) => T::from_f64(nd),
        None => T::from_f64(f64::NAN),
    };
    let mut out = BlockData::try_filled::<T>(bands, w.height, w.width, fill)?;
    let (sw, sh) = (core.src_size.0 as f64, core.src_size.1 as f64);
    let mut o = T::view_mut(&mut out).ok_or_else(|| FloRastError::internal("tipo de bloque"))?;
    let (mut row, mut todo) = (Vec::with_capacity(w.width), Vec::new());
    for r in 0..w.height {
        if r % 16 == 0 {
            cancel.check()?;
        }
        coords.row(r, &mut row, &mut todo);
        for (c, &(x, y)) in row.iter().enumerate() {
            // Como gdalwarp: solo los puntos dentro del ráster de origen.
            if !(x >= 0.0 && y >= 0.0 && x < sw && y < sh) {
                continue;
            }
            for b in 0..bands {
                let v = match core.resampling {
                    Resampling::Nearest => src.get(b, x.floor() as i64, y.floor() as i64),
                    Resampling::Bilinear => bilinear(&src, b, x, y),
                    Resampling::Cubic => cubic(&src, b, x, y).or_else(|| bilinear(&src, b, x, y)),
                };
                let Some(v) = v else { continue };
                let v = if float || core.resampling == Resampling::Nearest {
                    v
                } else {
                    (v + 0.5).floor()
                };
                let mut t = T::from_f64(v);
                // Un valor válido igual al nodata se desplaza (como gdalwarp).
                if let Some(nd) = nodata
                    && !float
                    && t == T::from_f64(nd)
                {
                    t = T::from_f64(nd + 1.0);
                    if t == T::from_f64(nd) {
                        t = T::from_f64(nd - 1.0);
                    }
                }
                o[[b, r, c]] = t;
            }
        }
    }
    if src.misses.get() > 0 {
        return Err(FloRastError::internal(format!(
            "warp: {} lecturas fuera de la ventana de origen {swin:?} (bloque {w:?}, celdas exactas {}/{})",
            src.misses.get(),
            coords.exact_cells,
            coords.cells
        )));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use florast_core::Crs;

    /// La malla aproximada respeta el error máximo frente a la transformación
    /// exacta en cada píxel (UTM 19S → 18S, bloques de varios tamaños).
    #[test]
    fn lattice_error_is_below_threshold_for_every_pixel() {
        let src = RasterSpec::new(
            10980,
            10980,
            1,
            DType::U16,
            Affine::north_up(699_960.0, 6_200_020.0, 10.0, 10.0),
            Crs::Epsg(32718),
        )
        .unwrap();
        let grid = Grid {
            width: 4096,
            height: 4096,
            transform: Affine::north_up(207_000.0, 6_156_000.0, 10.0, 10.0),
            crs: Crs::Epsg(32719),
        };
        let core = Core {
            spec: grid.spec_like(&src),
            src_nodata: None,
            alpha: None,
            to_src: CrsTransform::new(grid.crs, src.crs).unwrap(),
            tgt: grid.transform,
            src_inv: (699_960.0, 10.0, 6_200_020.0, -10.0),
            src_size: (10980, 10980),
            resampling: Resampling::Bilinear,
            footprint: None,
        };
        let cancel = CancelToken::new();
        let mut worst: f64 = 0.0;
        for w in [
            Window::new(0, 0, 512, 512),
            Window::new(3000, 1000, 1024, 1024),
            Window::new(17, 3, 33, 7),
            Window::new(100, 4095, 300, 1),
        ] {
            let co = Coords::new(&core, w, &cancel).unwrap();
            let (mut row, mut todo) = (Vec::new(), Vec::new());
            let mut exact = Vec::with_capacity(w.pixels());
            for r in 0..w.height {
                for c in 0..w.width {
                    exact.push(((w.col + c) as f64 + 0.5, (w.row + r) as f64 + 0.5));
                }
            }
            core.map(&mut exact);
            for r in 0..w.height {
                co.row(r, &mut row, &mut todo);
                for c in 0..w.width {
                    let (x, y) = row[c];
                    let (ex, ey) = exact[r * w.width + c];
                    worst = worst.max((x - ex).abs().max((y - ey).abs()));
                }
            }
        }
        eprintln!("error máximo de la malla (paso {LATTICE_STEP}): {worst:.2e} px");
        // Mismo píxel, misma posición con cualquier bloque.
        let a = Coords::new(&core, Window::new(0, 0, 100, 100), &cancel).unwrap();
        let b = Coords::new(&core, Window::new(37, 61, 5, 3), &cancel).unwrap();
        let (mut ra, mut rb, mut t) = (Vec::new(), Vec::new(), Vec::new());
        a.row(61 + 2, &mut ra, &mut t);
        b.row(2, &mut rb, &mut t);
        assert_eq!(ra[37 + 4], rb[4]);
        assert!(worst <= MAX_ERROR_PX, "{worst}");
    }
}
