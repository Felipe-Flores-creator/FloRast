// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Segmentación semántica por teselas con solape, como fuente de bloques.
//!
//! **Teselas globales.** Las teselas de `tile × tile` píxeles forman una
//! grilla fija sobre todo el ráster, que empieza `overlap / 2` píxeles antes
//! del borde y avanza de `tile − overlap` en `tile − overlap`. Fuera del
//! ráster la entrada es "sin dato". Cada píxel de salida es el promedio,
//! ponderado con una ventana de Hann (seno²), de las probabilidades de todas
//! las teselas que lo cubren, sumadas siempre en el mismo orden (por filas
//! de teselas). Así no se notan los bordes de las teselas, y el resultado es
//! **idéntico bit a bit** cualquiera sea el tamaño o el orden de los bloques
//! de salida.
//!
//! **Memoria.** Cada bloque declara lo que usa: la ventana de entrada que
//! cubre sus teselas, los acumuladores, la salida y el trabajo del modelo
//! por tesela ([`Segmenter::scratch_bytes`]). El motor lo reserva antes de
//! leer.
//!
//! **Sin dato.** Un píxel sin dato en todas las bandas de entrada queda sin
//! dato en la salida (255 en clases, NaN en probabilidades). Dentro de la
//! red, un valor sin dato se reemplaza por 0 después de normalizar (es decir,
//! por la media de la banda).

use std::sync::Arc;

use florast_core::{
    BlockData, BlockSource, CancelToken, DType, Element, Fetched, FloRastError, RasterSpec,
    ReadCost, ReadPlan, Reservation, Result, SourceCtx, Window, with_block,
};
use ndarray::{Array2, Array3, ArrayView3};

/// Un modelo de segmentación: de una imagen normalizada `(bandas, T, T)` a
/// probabilidades `(clases, T, T)` que suman 1 por píxel.
pub trait Segmenter: Send + Sync {
    /// Bandas de entrada.
    fn bands(&self) -> usize;
    /// Clases de salida.
    fn classes(&self) -> usize;
    /// El lado de la tesela debe ser múltiplo de este número (p. ej. `2^d`
    /// en una U-Net de profundidad `d`).
    fn multiple(&self) -> usize;
    /// Memoria de trabajo del modelo para una tesela de `tile × tile`
    /// (bytes, cota superior).
    fn scratch_bytes(&self, tile: usize) -> u64;
    /// Probabilidades de una tesela.
    fn predict(&self, input: ArrayView3<'_, f32>) -> Result<Array3<f32>>;
}

/// Qué entrega la segmentación.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegmentOutput {
    /// Una banda `u8`: la clase más probable (0 a `clases − 1`), 255 = sin dato.
    Classes,
    /// Una banda `f32` por clase con su probabilidad, NaN = sin dato.
    Probabilities,
}

/// Opciones de la segmentación.
#[derive(Debug, Clone)]
pub struct SegmentOptions {
    /// Lado de la tesela (píxeles).
    pub tile: usize,
    /// Solape entre teselas vecinas (píxeles, par y menor que `tile`).
    pub overlap: usize,
    /// Media de cada banda de entrada (para normalizar).
    pub mean: Vec<f32>,
    /// Desviación estándar de cada banda de entrada.
    pub std: Vec<f32>,
    /// Salida.
    pub output: SegmentOutput,
}

/// Valor de "sin dato" de la salida en clases.
pub const NODATA_CLASS: u8 = 255;

/// Peso mínimo de la ventana (para que todo píxel cubierto tenga peso).
const MIN_WEIGHT: f32 = 1e-4;

struct Inner {
    src: Arc<dyn BlockSource>,
    model: Arc<dyn Segmenter>,
    opts: SegmentOptions,
    spec: RasterSpec,
    /// Peso de la ventana a lo largo de un eje de la tesela.
    weight: Vec<f32>,
}

/// Fuente de bloques con la segmentación de `src`.
#[derive(Clone)]
pub struct Segmentation(Arc<Inner>);

/// Teselas `k` (en `0..`) de un eje de largo `len` que tocan `[a, b)`, con
/// su origen (puede ser negativo).
fn tiles_touching(
    len: usize,
    tile: usize,
    overlap: usize,
    a: usize,
    b: usize,
) -> Vec<(usize, i64)> {
    let stride = (tile - overlap) as i64;
    let start = -((overlap / 2) as i64);
    let end = len as i64 + (overlap / 2) as i64;
    let mut out = Vec::new();
    let mut k = 0usize;
    loop {
        let o = start + k as i64 * stride;
        if o < b as i64 && o + tile as i64 > a as i64 {
            out.push((k, o));
        }
        if o + tile as i64 >= end || o >= b as i64 {
            break;
        }
        k += 1;
    }
    out
}

impl Segmentation {
    /// Segmenta `src` con `model`.
    pub fn new(
        src: Arc<dyn BlockSource>,
        model: Arc<dyn Segmenter>,
        opts: SegmentOptions,
    ) -> Result<Self> {
        let s = src.spec().clone();
        let bad = |m: String| Err(FloRastError::InvalidInput(m));
        if s.bands != model.bands() {
            return bad(format!(
                "el modelo espera {} bandas y el ráster tiene {}",
                model.bands(),
                s.bands
            ));
        }
        let m = model.multiple().max(1);
        if opts.tile == 0 || !opts.tile.is_multiple_of(m) {
            return bad(format!(
                "la tesela ({}) debe ser múltiplo de {m}",
                opts.tile
            ));
        }
        if !opts.overlap.is_multiple_of(2) || opts.overlap >= opts.tile {
            return bad(format!(
                "el solape ({}) debe ser par y menor que la tesela ({})",
                opts.overlap, opts.tile
            ));
        }
        if opts.mean.len() != s.bands || opts.std.len() != s.bands {
            return bad(format!(
                "se esperaban {} medias y desviaciones (una por banda)",
                s.bands
            ));
        }
        if opts.std.iter().any(|&v| !(v.is_finite() && v > 0.0))
            || opts.mean.iter().any(|v| !v.is_finite())
        {
            return bad("las medias deben ser finitas y las desviaciones positivas".into());
        }
        let classes = model.classes();
        if classes == 0 || (opts.output == SegmentOutput::Classes && classes > 255) {
            return bad(format!("número de clases inválido: {classes}"));
        }
        let (bands, dtype, nodata) = match opts.output {
            SegmentOutput::Classes => (1, DType::U8, f64::from(NODATA_CLASS)),
            SegmentOutput::Probabilities => (classes, DType::F32, f64::NAN),
        };
        let mut spec = RasterSpec::new(s.width, s.height, bands, dtype, s.transform, s.crs)?;
        spec.nodata = Some(nodata);
        let t = opts.tile as f32;
        let weight = (0..opts.tile)
            .map(|i| {
                let v = (std::f32::consts::PI * (i as f32 + 0.5) / t).sin();
                (v * v).max(MIN_WEIGHT)
            })
            .collect();
        Ok(Self(Arc::new(Inner {
            src,
            model,
            opts,
            spec,
            weight,
        })))
    }
}

/// Teselas que tocan un bloque y la ventana de entrada que las cubre.
struct Zone {
    cols: Vec<(usize, i64)>,
    rows: Vec<(usize, i64)>,
    read: Window,
}

impl Inner {
    fn zone(&self, w: Window) -> Result<Zone> {
        let s = &self.spec;
        let (t, o) = (self.opts.tile, self.opts.overlap);
        let cols = tiles_touching(s.width, t, o, w.col, w.col + w.width);
        let rows = tiles_touching(s.height, t, o, w.row, w.row + w.height);
        let span = |v: &[(usize, i64)], len: usize| -> Option<(usize, usize)> {
            let a = v.first()?.1.max(0) as usize;
            let b = ((v.last()?.1 + t as i64).min(len as i64)) as usize;
            Some((a, b))
        };
        let ((c0, c1), (r0, r1)) = span(&cols, s.width)
            .zip(span(&rows, s.height))
            .ok_or_else(|| FloRastError::internal("bloque sin teselas"))?;
        Ok(Zone {
            cols,
            rows,
            read: Window::new(c0, r0, c1 - c0, r1 - r0),
        })
    }

    fn scratch(&self, z: &Zone, w: Window) -> u64 {
        let t = self.opts.tile as u64;
        let (b, c) = (self.spec_in().bands as u64, self.model.classes() as u64);
        let read = z.read.pixels() as u64 * b * 4;
        let acc = w.pixels() as u64 * (c + 1) * 4;
        let tile_io = t * t * (b + c) * 4;
        read + acc + tile_io + self.model.scratch_bytes(self.opts.tile)
    }

    fn spec_in(&self) -> &RasterSpec {
        self.src.spec()
    }

    /// Entrada de la red en `read` (bandas, filas, columnas), normalizada,
    /// con NaN donde no hay dato.
    fn normalized(&self, block: &BlockData, read: Window) -> Result<Array3<f32>> {
        let s = self.spec_in();
        let (mean, std) = (&self.opts.mean, &self.opts.std);
        let nodata = s.nodata;
        with_block!(block, a => {
            if a.dim() != (s.bands, read.height, read.width) {
                return Err(FloRastError::internal("bloque de entrada de otro tamaño"));
            }
            Ok(Array3::from_shape_fn(a.dim(), |(k, r, c)| {
                let v = a[[k, r, c]].to_f64();
                if nodata == Some(v) || !v.is_finite() {
                    f32::NAN
                } else {
                    (v as f32 - mean[k]) / std[k]
                }
            }))
        })
    }

    fn compute(
        &self,
        w: Window,
        block: &BlockData,
        z: &Zone,
        cancel: &CancelToken,
    ) -> Result<BlockData> {
        let x = self.normalized(block, z.read)?;
        let (t, bands, classes) = (self.opts.tile, self.spec_in().bands, self.model.classes());
        let mut acc = Array3::<f32>::zeros((classes, w.height, w.width));
        let mut wsum = Array2::<f32>::zeros((w.height, w.width));
        let mut input = Array3::<f32>::zeros((bands, t, t));
        let (rc, rr) = (z.read.col as i64, z.read.row as i64);
        for &(_, oy) in &z.rows {
            for &(_, ox) in &z.cols {
                cancel.check()?;
                // Entrada de la tesela: fuera del ráster o sin dato → 0.
                for ((k, i, j), d) in input.indexed_iter_mut() {
                    let (y, xx) = (oy + i as i64 - rr, ox + j as i64 - rc);
                    let v = if y >= 0 && xx >= 0 {
                        x.get((k, y as usize, xx as usize))
                            .copied()
                            .unwrap_or(f32::NAN)
                    } else {
                        f32::NAN
                    };
                    *d = if v.is_nan() { 0.0 } else { v };
                }
                let p = self.model.predict(input.view())?;
                if p.dim() != (classes, t, t) {
                    return Err(FloRastError::internal(format!(
                        "el modelo entregó {:?} y se esperaba {:?}",
                        p.dim(),
                        (classes, t, t)
                    )));
                }
                // Parte de la tesela dentro del bloque.
                let i0 = (w.row as i64 - oy).max(0) as usize;
                let i1 = ((w.row + w.height) as i64 - oy).min(t as i64).max(0) as usize;
                let j0 = (w.col as i64 - ox).max(0) as usize;
                let j1 = ((w.col + w.width) as i64 - ox).min(t as i64).max(0) as usize;
                for i in i0..i1 {
                    let r = (oy + i as i64 - w.row as i64) as usize;
                    for j in j0..j1 {
                        let c = (ox + j as i64 - w.col as i64) as usize;
                        let wt = self.weight[i] * self.weight[j];
                        wsum[[r, c]] += wt;
                        for k in 0..classes {
                            acc[[k, r, c]] += wt * p[[k, i, j]];
                        }
                    }
                }
            }
        }
        // Sin dato donde ninguna banda tiene dato.
        let (oc, or) = (w.col - z.read.col, w.row - z.read.row);
        let empty = |r: usize, c: usize| (0..bands).all(|k| x[[k, r + or, c + oc]].is_nan());
        Ok(match self.opts.output {
            SegmentOutput::Probabilities => BlockData::F32(Array3::from_shape_fn(
                (classes, w.height, w.width),
                |(k, r, c)| {
                    if empty(r, c) {
                        f32::NAN
                    } else {
                        acc[[k, r, c]] / wsum[[r, c]]
                    }
                },
            )),
            SegmentOutput::Classes => BlockData::U8(Array3::from_shape_fn(
                (1, w.height, w.width),
                |(_, r, c)| {
                    if empty(r, c) {
                        return NODATA_CLASS;
                    }
                    // Primera clase con la mayor probabilidad (empates → la menor).
                    let mut best = 0;
                    for k in 1..classes {
                        if acc[[k, r, c]] > acc[[best, r, c]] {
                            best = k;
                        }
                    }
                    best as u8
                },
            )),
        })
    }
}

impl BlockSource for Segmentation {
    fn spec(&self) -> &RasterSpec {
        &self.0.spec
    }

    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        let s = &self.0;
        let zone = s.zone(window)?;
        let inner = s.src.plan(zone.read, ctx)?;
        let c = inner.cost();
        let out = (window.pixels() * s.spec.bands * s.spec.dtype.size_bytes()) as u64;
        let cost = ReadCost {
            load: c.load,
            decoded: c.decoded + out + s.scratch(&zone, window),
        };
        Ok(Box::new(Plan {
            seg: Arc::clone(s),
            window,
            zone,
            inner,
            cost,
        }))
    }
}

struct Plan {
    seg: Arc<Inner>,
    window: Window,
    zone: Zone,
    inner: Box<dyn ReadPlan>,
    cost: ReadCost,
}

impl ReadPlan for Plan {
    fn cost(&self) -> ReadCost {
        self.cost
    }

    fn start(
        self: Box<Self>,
        load: Reservation,
    ) -> futures::future::BoxFuture<'static, Result<Box<dyn Fetched>>> {
        let Plan {
            seg,
            window,
            zone,
            inner,
            ..
        } = *self;
        let fut = inner.start(load);
        Box::pin(async move {
            let part = fut.await?;
            Ok(Box::new(Ready {
                seg,
                window,
                zone,
                part,
            }) as Box<dyn Fetched>)
        })
    }
}

struct Ready {
    seg: Arc<Inner>,
    window: Window,
    zone: Zone,
    part: Box<dyn Fetched>,
}

impl Fetched for Ready {
    fn decode(self: Box<Self>, cancel: &CancelToken) -> Result<BlockData> {
        let block = self.part.decode(cancel)?;
        self.seg.compute(self.window, &block, &self.zone, cancel)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use florast_core::{Affine, ComputePool, Crs, MemoryBudget, TileCache};

    /// Fuente en memoria `f32` de 2 bandas.
    struct Mem(RasterSpec, Arc<Array3<f32>>);
    struct MemPlan(Arc<Array3<f32>>, Window);
    struct MemDone(Arc<Array3<f32>>, Window);
    impl BlockSource for Mem {
        fn spec(&self) -> &RasterSpec {
            &self.0
        }
        fn plan(&self, w: Window, _: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
            Ok(Box::new(MemPlan(Arc::clone(&self.1), w)))
        }
    }
    impl ReadPlan for MemPlan {
        fn cost(&self) -> ReadCost {
            ReadCost {
                load: 0,
                decoded: (self.1.pixels() * 2 * 4) as u64,
            }
        }
        fn start(
            self: Box<Self>,
            _: Reservation,
        ) -> futures::future::BoxFuture<'static, Result<Box<dyn Fetched>>> {
            Box::pin(async move { Ok(Box::new(MemDone(self.0, self.1)) as Box<dyn Fetched>) })
        }
    }
    impl Fetched for MemDone {
        fn decode(self: Box<Self>, _: &CancelToken) -> Result<BlockData> {
            let w = self.1;
            Ok(BlockData::F32(Array3::from_shape_fn(
                (2, w.height, w.width),
                |(k, r, c)| self.0[[k, w.row + r, w.col + c]],
            )))
        }
    }

    /// "Modelo" de 2 clases que depende de la posición en la tesela (para
    /// que el solape importe): p1 = sigmoide(x0 + 0.1·(i − j)).
    struct Fake;
    impl Segmenter for Fake {
        fn bands(&self) -> usize {
            2
        }
        fn classes(&self) -> usize {
            2
        }
        fn multiple(&self) -> usize {
            4
        }
        fn scratch_bytes(&self, tile: usize) -> u64 {
            (tile * tile * 8) as u64
        }
        fn predict(&self, x: ArrayView3<'_, f32>) -> Result<Array3<f32>> {
            let (_, h, w) = x.dim();
            Ok(Array3::from_shape_fn((2, h, w), |(k, i, j)| {
                let z = x[[0, i, j]] + 0.1 * (i as f32 - j as f32);
                let p = 1.0 / (1.0 + (-z).exp());
                if k == 1 { p } else { 1.0 - p }
            }))
        }
    }

    fn source(w: usize, h: usize) -> Arc<dyn BlockSource> {
        let mut spec = RasterSpec::new(
            w,
            h,
            2,
            DType::F32,
            Affine::north_up(0.0, h as f64, 1.0, 1.0),
            Crs::Epsg(32719),
        )
        .unwrap();
        spec.nodata = Some(-9999.0);
        let data = Array3::from_shape_fn((2, h, w), |(k, r, c)| {
            if r < 3 && c < 3 {
                -9999.0
            } else {
                ((r * 7 + c * 3 + k) % 11) as f32 - 5.0
            }
        });
        Arc::new(Mem(spec, Arc::new(data)))
    }

    fn opts(output: SegmentOutput) -> SegmentOptions {
        SegmentOptions {
            tile: 16,
            overlap: 6,
            mean: vec![0.0, 0.0],
            std: vec![1.0, 2.0],
            output,
        }
    }

    fn read(src: &dyn BlockSource, w: Window) -> BlockData {
        let budget = MemoryBudget::new(u64::MAX);
        let cache = TileCache::new(&budget, 0);
        let compute = ComputePool::inline();
        let ctx = SourceCtx {
            cache: &cache,
            compute: &compute,
            budget: &budget,
        };
        let p = src.plan(w, &ctx).unwrap();
        let load = budget.try_reserve(p.cost().load).unwrap();
        let f = futures::executor::block_on(p.start(load)).unwrap();
        f.decode(&CancelToken::new()).unwrap()
    }

    /// Mosaico de bloques de `bw × bh` (en el orden dado) en un ráster.
    fn by_blocks(seg: &Segmentation, bw: usize, bh: usize, reverse: bool) -> Array3<f32> {
        let s = seg.spec().clone();
        let mut out = Array3::<f32>::zeros((s.bands, s.height, s.width));
        let mut ws = Vec::new();
        for r in (0..s.height).step_by(bh) {
            for c in (0..s.width).step_by(bw) {
                ws.push(Window::new(c, r, bw.min(s.width - c), bh.min(s.height - r)));
            }
        }
        if reverse {
            ws.reverse();
        }
        for w in ws {
            let b = read(seg, w);
            let BlockData::F32(a) = b else { unreachable!() };
            for ((k, r, c), v) in a.indexed_iter() {
                out[[k, w.row + r, w.col + c]] = *v;
            }
        }
        out
    }

    #[test]
    fn tiles_cover_the_axis_with_margin() {
        let t = tiles_touching(37, 16, 6, 0, 37);
        assert_eq!(t.first().unwrap().1, -3);
        assert!(t.last().unwrap().1 + 16 >= 40);
        for p in t.windows(2) {
            assert_eq!(p[1].1 - p[0].1, 10);
        }
        // Un bloque interior solo ve sus teselas.
        let inner = tiles_touching(100, 16, 6, 40, 50);
        assert!(inner.iter().all(|&(_, o)| o < 50 && o + 16 > 40));
    }

    #[test]
    fn result_is_identical_for_any_blocking() {
        let seg = Segmentation::new(
            source(37, 29),
            Arc::new(Fake),
            opts(SegmentOutput::Probabilities),
        )
        .unwrap();
        let whole = by_blocks(&seg, 37, 29, false);
        for (bw, bh, rev) in [(8, 8, false), (13, 5, true), (1, 29, false), (37, 1, true)] {
            let other = by_blocks(&seg, bw, bh, rev);
            // Igualdad bit a bit, incluidos los NaN de "sin dato".
            let same = whole
                .iter()
                .zip(other.iter())
                .all(|(a, b)| a.to_bits() == b.to_bits());
            assert!(same, "bloques {bw}×{bh}");
        }
        // Probabilidades válidas y sin dato en la esquina.
        assert!(whole[[0, 0, 0]].is_nan() && whole[[1, 2, 2]].is_nan());
        for r in 3..29 {
            for c in 3..37 {
                let s = whole[[0, r, c]] + whole[[1, r, c]];
                assert!((s - 1.0).abs() < 1e-5);
            }
        }
    }

    #[test]
    fn classes_are_argmax_with_nodata() {
        let src = source(20, 20);
        let p = Segmentation::new(
            Arc::clone(&src),
            Arc::new(Fake),
            opts(SegmentOutput::Probabilities),
        )
        .unwrap();
        let k = Segmentation::new(src, Arc::new(Fake), opts(SegmentOutput::Classes)).unwrap();
        let w = Window::new(0, 0, 20, 20);
        let (BlockData::F32(pa), BlockData::U8(ka)) = (read(&p, w), read(&k, w)) else {
            unreachable!()
        };
        assert_eq!(ka[[0, 0, 0]], NODATA_CLASS);
        for r in 3..20 {
            for c in 3..20 {
                let want = u8::from(pa[[1, r, c]] > pa[[0, r, c]]);
                assert_eq!(ka[[0, r, c]], want);
            }
        }
    }

    #[test]
    fn rejects_mismatches() {
        let src = source(20, 20);
        let mut o = opts(SegmentOutput::Classes);
        o.tile = 18;
        assert!(Segmentation::new(Arc::clone(&src), Arc::new(Fake), o).is_err());
        let mut o = opts(SegmentOutput::Classes);
        o.overlap = 5;
        assert!(Segmentation::new(Arc::clone(&src), Arc::new(Fake), o).is_err());
        let mut o = opts(SegmentOutput::Classes);
        o.std = vec![1.0, 0.0];
        assert!(Segmentation::new(src, Arc::new(Fake), o).is_err());
    }
}
