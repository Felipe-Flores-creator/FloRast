// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Muestra de píxeles etiquetados para los modelos clásicos.
//!
//! - **Cada píxel, una vez.** Se recorren los bloques de la división
//!   recortados al ráster (partidos en ventanas chicas), sin solape: un
//!   píxel no se repite ni en la muestra ni en las métricas.
//! - **Determinista.** Cada píxel recibe una prioridad que solo depende de
//!   la semilla y de su lugar; quedan los mejores de cada clase. El orden en
//!   que se recorren las ventanas no cambia el resultado.
//! - **Repartida entre polígonos.** La prioridad se pondera por 1 / píxeles
//!   del polígono (Efraimidis y Spirakis, 2006): uno enorme no llena la
//!   muestra de su clase.
//! - **Sin fuga.** Con texturas de radio `r`, dos píxeles comparten vecinos
//!   hasta una distancia `2r`. Entrenamiento descarta lo que quede así de
//!   cerca de validación o prueba, y validación lo que quede cerca de prueba.
//! - **Memoria fija**, reservada antes de leer.

use std::collections::BinaryHeap;
use std::sync::Arc;

use florast_core::{
    BlockSource, CancelToken, FloRastError, Reservation, Result, SourceCtx, Window,
};
use ndarray::{Array2, Array3, Axis};

use crate::chip::{read_chip_with, reserve};
use crate::features::{FeatureSet, Missing};
use crate::labels::Labels;
use crate::metrics::IGNORE;
use crate::split::{SpatialSplit, Split, mix, unit};

/// Lado máximo de las ventanas que se leen (píxeles).
const WINDOW: usize = 256;

/// Qué es un píxel que ningún polígono cubre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unlabeled {
    /// No se sabe: no se usa para entrenar ni para medir.
    Ignore,
    /// Es de la clase 0, `"fondo"`.
    Background,
}

/// División de los píxeles de una imagen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PixelSplit {
    /// La imagen entera.
    Whole(Split),
    /// Por bloques.
    Blocks(SpatialSplit),
}

/// Una imagen con sus etiquetas y su división.
#[derive(Clone)]
pub struct PixelImage {
    /// Ráster.
    pub source: Arc<dyn BlockSource>,
    /// Polígonos.
    pub labels: Labels,
    /// División.
    pub split: PixelSplit,
}

/// Imágenes etiquetadas, listas para recorrer píxel a píxel.
pub struct PixelData {
    images: Vec<PixelImage>,
    features: FeatureSet,
    unlabeled: Unlabeled,
    classes: usize,
}

/// Opciones de [`sample_pixels`].
#[derive(Debug, Clone, Copy)]
pub struct SampleOptions {
    /// De qué división se toma.
    pub split: Split,
    /// Máximo de píxeles por clase.
    pub per_class: usize,
    /// Semilla.
    pub seed: u64,
}

/// Píxeles elegidos, ordenados por clase y lugar.
#[derive(Debug)]
pub struct SampleSet {
    /// Variables: una fila por píxel.
    pub x: Array2<f32>,
    /// Clase de cada fila.
    pub y: Vec<u8>,
    /// Lugar de cada fila: (imagen, fila, columna).
    pub at: Vec<(usize, usize, usize)>,
    /// Píxeles elegidos de cada clase.
    pub counts: Vec<usize>,
    /// Píxeles etiquetados que había de cada clase, con dato.
    pub available: Vec<u64>,
    _memory: Reservation,
}

impl SampleSet {
    /// Muestra ya armada, para probar los modelos sin rásteres.
    pub fn from_parts(x: Array2<f32>, y: Vec<u8>, memory: Reservation) -> Self {
        Self {
            x,
            y,
            at: Vec::new(),
            counts: Vec::new(),
            available: Vec::new(),
            _memory: memory,
        }
    }
}

/// Lugar de un píxel en la muestra de su clase. Ordena por prioridad (menor
/// es mejor); el lugar en la imagen desempata.
#[derive(Debug, Clone, Copy)]
struct Entry {
    key: f64,
    at: (usize, usize, usize),
    slot: usize,
}

impl Ord for Entry {
    fn cmp(&self, o: &Self) -> std::cmp::Ordering {
        self.key.total_cmp(&o.key).then(self.at.cmp(&o.at))
    }
}
impl PartialOrd for Entry {
    fn partial_cmp(&self, o: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl PartialEq for Entry {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o).is_eq()
    }
}
impl Eq for Entry {}

/// Los mejores `cap` píxeles de una clase, con sus variables.
struct Best {
    cap: usize,
    /// El peor de los elegidos queda arriba.
    heap: BinaryHeap<Entry>,
    x: Vec<f32>,
}

impl Best {
    fn offer(&mut self, key: f64, at: (usize, usize, usize), x: impl Iterator<Item = f32>) {
        let mut e = Entry { key, at, slot: 0 };
        if self.heap.len() < self.cap {
            e.slot = self.heap.len();
            self.x.extend(x);
            self.heap.push(e);
        } else if let Some(mut worst) = self.heap.peek_mut()
            && e < *worst
        {
            e.slot = worst.slot;
            let n = self.x.len() / self.cap;
            self.x
                .iter_mut()
                .skip(e.slot * n)
                .take(n)
                .zip(x)
                .for_each(|(a, b)| *a = b);
            *worst = e;
        }
    }
}

fn invalid(m: String) -> FloRastError {
    FloRastError::InvalidInput(m)
}

impl PixelData {
    /// Junta las imágenes. Todas deben tener las bandas de `features` y la
    /// misma lista de clases en sus etiquetas.
    pub fn new(
        images: Vec<PixelImage>,
        features: FeatureSet,
        unlabeled: Unlabeled,
    ) -> Result<Self> {
        let names = images.first().map_or(0, |i| i.labels.names().len());
        let classes = names + usize::from(unlabeled == Unlabeled::Background);
        if classes < 2 {
            return Err(invalid(
                "se necesitan al menos dos clases: etiquete otra, o cuente lo no etiquetado \
                 como fondo (unlabeled=\"background\")"
                    .into(),
            ));
        }
        if classes > usize::from(IGNORE) {
            return Err(invalid(format!("demasiadas clases: {classes}")));
        }
        let first = images.first().map(|i| i.labels.names().to_vec());
        for i in &images {
            if i.source.spec().bands != features.bands() {
                return Err(invalid(format!(
                    "una imagen tiene {} bandas y se esperaban {}",
                    i.source.spec().bands,
                    features.bands()
                )));
            }
            if Some(i.labels.names()) != first.as_deref() {
                return Err(FloRastError::internal("imágenes con distinta lista de clases"));
            }
            if let PixelSplit::Blocks(s) = i.split
                && s.block() <= 2 * features.radius()
            {
                return Err(invalid(format!(
                    "`block` ({}) debe ser mayor que el doble del radio de las texturas ({})",
                    s.block(),
                    features.radius()
                )));
            }
        }
        Ok(Self {
            images,
            features,
            unlabeled,
            classes,
        })
    }

    /// Las imágenes.
    pub fn images(&self) -> &[PixelImage] {
        &self.images
    }

    /// Variables.
    pub fn features(&self) -> &FeatureSet {
        &self.features
    }

    /// Número de clases, con el fondo si cuenta.
    pub fn classes(&self) -> usize {
        self.classes
    }

    /// Ventanas `(imagen, ventana)` que cubren una sola vez los píxeles de
    /// `split`. Se omiten las que no pueden tener etiquetas.
    pub fn windows(&self, split: Split) -> Vec<(usize, Window)> {
        let mut out = Vec::new();
        for (i, im) in self.images.iter().enumerate() {
            let s = im.source.spec();
            let block = match im.split {
                PixelSplit::Whole(x) if x != split => continue,
                PixelSplit::Whole(_) => s.width.max(s.height),
                PixelSplit::Blocks(b) => b.block(),
            };
            let cuts = |len: usize| {
                (0..len).step_by(block.max(1)).flat_map(move |a| {
                    let end = (a + block).min(len);
                    (a..end)
                        .step_by(WINDOW)
                        .map(move |x| (x, (end - x).min(WINDOW)))
                })
            };
            for (row, height) in cuts(s.height) {
                for (col, width) in cuts(s.width) {
                    let w = Window::new(col, row, width, height);
                    let mine = match im.split {
                        PixelSplit::Whole(_) => true,
                        PixelSplit::Blocks(b) => b.of_block(col / block, row / block) == split,
                    };
                    if mine && (self.unlabeled == Unlabeled::Background || im.labels.touches(w)) {
                        out.push((i, w));
                    }
                }
            }
        }
        out
    }

    /// Número de polígono más 1 (0 = ninguno) y clase de cada píxel de `w`.
    /// La clase es [`IGNORE`] en lo que no cuenta: lo no etiquetado (si se
    /// ignora) y lo que está demasiado cerca de una división más protegida.
    fn truth(&self, image: usize, w: Window) -> Result<(Array2<u32>, Array2<u8>)> {
        let im = self
            .images
            .get(image)
            .ok_or_else(|| FloRastError::internal("imagen inexistente"))?;
        let ids = im.labels.ids(w);
        let near = self.near(im, w);
        let class = Array2::from_shape_fn(ids.dim(), |(r, c)| {
            if near(w.row + r, w.col + c) {
                return IGNORE;
            }
            // 0 = sin polígono; 1..=n = clase.
            let k = match ids[[r, c]] {
                0 => 0,
                id => im.labels.class_of(id as usize - 1),
            };
            match self.unlabeled {
                Unlabeled::Background => k,
                Unlabeled::Ignore => k.checked_sub(1).unwrap_or(IGNORE),
            }
        });
        Ok((ids, class))
    }

    /// Clase de cada píxel de `w` (una de [`PixelData::windows`]), con
    /// [`IGNORE`] en los que no cuentan.
    pub fn classes_in(&self, image: usize, w: Window) -> Result<Array2<u8>> {
        Ok(self.truth(image, w)?.1)
    }

    /// Si un píxel (fila, columna) de `w` comparte vecinos con una división
    /// más protegida que la suya (entrenamiento < validación < prueba).
    fn near(&self, im: &PixelImage, w: Window) -> impl Fn(usize, usize) -> bool + use<> {
        let reach = 2 * self.features.radius();
        let s = im.source.spec();
        let (width, height) = (s.width, s.height);
        let blocks = match im.split {
            PixelSplit::Blocks(b) if reach > 0 => Some((b, b.block())),
            _ => None,
        };
        let own = blocks.map(|(b, n)| b.of_block(w.col / n, w.row / n));
        move |row, col| {
            let (Some((b, n)), Some(own)) = (blocks, own) else {
                return false;
            };
            // `reach < n`: entre dos de estos puntos no cabe un bloque entero.
            let around = |i: usize, len: usize| {
                [i.saturating_sub(reach), i, (i + reach).min(len - 1)].map(|p| p / n)
            };
            let cols = around(col, width);
            around(row, height)
                .iter()
                .any(|&y| cols.iter().any(|&x| b.of_block(x, y) > own))
        }
    }

    /// Variables de `w`, como `(filas, columnas, variables)`, con la memoria
    /// que ocupan.
    pub async fn read(
        &self,
        image: usize,
        w: Window,
        ctx: &SourceCtx<'_>,
        cancel: &CancelToken,
    ) -> Result<(Array3<f32>, Reservation)> {
        let im = self
            .images
            .get(image)
            .ok_or_else(|| FloRastError::internal("imagen inexistente"))?;
        let s = im.source.spec();
        let outer = self.features.outer(w, s.width, s.height);
        let mut memory = reserve(
            ctx,
            self.features.cost(w, outer),
            "las variables de los píxeles",
        )?;
        // Valores originales: qué es «sin dato» lo decide `Missing`.
        let chip = read_chip_with(im.source.as_ref(), outer, ctx, cancel, false).await?;
        let inner = Window::new(w.col - outer.col, w.row - outer.row, w.width, w.height);
        let x = self
            .features
            .compute(chip.image.view(), inner, Missing::of(s))?;
        memory.shrink_to((x.len() * 4) as u64);
        Ok((x, memory))
    }
}

/// Elige hasta `per_class` píxeles etiquetados de cada clase en una división
/// y calcula sus variables. Una clase sin píxeles queda con 0 en `counts`:
/// quien llama decide si eso es un error.
///
/// `progress(hechas, total)` avisa las ventanas ya leídas.
pub async fn sample_pixels(
    data: &PixelData,
    o: &SampleOptions,
    ctx: &SourceCtx<'_>,
    cancel: &CancelToken,
    progress: &dyn Fn(usize, usize),
) -> Result<SampleSet> {
    if o.per_class == 0 {
        return Err(invalid("`samples_per_class` debe ser mayor que 0".into()));
    }
    let (n, k) = (data.features().len(), data.classes());
    let areas: Vec<Vec<u64>> = data.images().iter().map(|i| i.labels.pixel_counts()).collect();
    // Tope por clase: no hace falta reservar más que lo que hay etiquetado.
    let background = data.unlabeled == Unlabeled::Background;
    let mut most = vec![0u64; k];
    for (im, areas) in data.images().iter().zip(&areas) {
        for (i, a) in areas.iter().enumerate() {
            let c = usize::from(im.labels.class_of(i)).checked_sub(usize::from(!background));
            if let Some(m) = c.and_then(|c| most.get_mut(c)) {
                *m += a;
            }
        }
        if background && let Some(m) = most.first_mut() {
            *m += (im.source.spec().width * im.source.spec().height) as u64;
        }
    }
    let caps: Vec<usize> = most
        .iter()
        .map(|&m| usize::try_from(m).unwrap_or(usize::MAX).min(o.per_class))
        .collect();
    let total: usize = caps.iter().sum();
    let row = (n * 4 + size_of::<Entry>()) as u64;
    // El doble: al final se copian, ya ordenados.
    let mut memory = reserve(ctx, 2 * row * total as u64, "la muestra de píxeles")?;
    let mut best: Vec<Best> = caps
        .iter()
        .map(|&cap| Best {
            cap,
            heap: BinaryHeap::with_capacity(cap),
            x: Vec::with_capacity(cap * n),
        })
        .collect();

    let mut available = vec![0u64; k];
    let windows = data.windows(o.split);
    for (done, &(image, w)) in windows.iter().enumerate() {
        cancel.check()?;
        progress(done, windows.len());
        let (ids, class) = data.truth(image, w)?;
        if class.iter().all(|c| *c == IGNORE) {
            continue;
        }
        let (x, _x_memory) = data.read(image, w, ctx, cancel).await?;
        for ((r, c), &class) in class.indexed_iter() {
            let (Some(b), Some(seen)) = (
                best.get_mut(usize::from(class)),
                available.get_mut(usize::from(class)),
            ) else {
                continue;
            };
            let px = x.index_axis(Axis(0), r).index_axis_move(Axis(0), c);
            if px.iter().any(|v| v.is_nan()) {
                continue;
            }
            *seen += 1;
            let at = (image, w.row + r, w.col + c);
            let area = match ids[[r, c]] {
                0 => 1,
                id => areas
                    .get(image)
                    .and_then(|a| a.get(id as usize - 1))
                    .copied()
                    .unwrap_or(1),
            };
            b.offer(priority(o.seed, at) * area as f64, at, px.iter().copied());
        }
    }
    progress(windows.len(), windows.len());

    let counts: Vec<usize> = best.iter().map(|b| b.heap.len()).collect();
    let total: usize = counts.iter().sum();
    let mut x = Vec::with_capacity(total * n);
    let mut y = Vec::with_capacity(total);
    let mut at = Vec::with_capacity(total);
    for (class, b) in best.into_iter().enumerate() {
        let mut chosen = b.heap.into_vec();
        chosen.sort_unstable_by_key(|e| e.at);
        for e in chosen {
            x.extend(b.x.iter().skip(e.slot * n).take(n));
            y.push(class as u8);
            at.push(e.at);
        }
    }
    memory.shrink_to(row * total as u64);
    Ok(SampleSet {
        x: Array2::from_shape_vec((total, n), x)
            .map_err(|e| FloRastError::internal(format!("forma de la muestra: {e}")))?,
        y,
        at,
        counts,
        available,
        _memory: memory,
    })
}

/// Prioridad de un píxel, sin ponderar: exponencial de media 1. Con peso `w`,
/// dividirla por `w` y quedarse con las menores es un muestreo ponderado sin
/// reemplazo.
fn priority(seed: u64, (image, row, col): (usize, usize, usize)) -> f64 {
    let h = mix(mix(mix(mix(seed) ^ image as u64) ^ row as u64) ^ col as u64);
    -(1.0 - unit(h)).ln()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use florast_core::{
        Affine, BlockData, ComputePool, Crs, DType, Fetched, MemoryBudget, RasterSpec, ReadCost,
        ReadPlan, TileCache,
    };
    use florast_vector::Layer;
    use futures::executor::block_on;
    use futures::future::BoxFuture;
    use std::collections::{HashMap, HashSet};

    /// Dos bandas: la columna y la fila. La columna 0 no tiene dato.
    struct Place(RasterSpec);
    struct Plan(Window);
    struct Done(Window);
    impl BlockSource for Place {
        fn spec(&self) -> &RasterSpec {
            &self.0
        }
        fn plan(&self, w: Window, _: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
            Ok(Box::new(Plan(w)))
        }
    }
    impl ReadPlan for Plan {
        fn cost(&self) -> ReadCost {
            ReadCost {
                load: 0,
                decoded: (self.0.pixels() * 8) as u64,
            }
        }
        fn start(self: Box<Self>, _: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
            Box::pin(async move { Ok(Box::new(Done(self.0)) as Box<dyn Fetched>) })
        }
    }
    impl Fetched for Done {
        fn decode(self: Box<Self>, _: &CancelToken) -> Result<BlockData> {
            let w = self.0;
            Ok(BlockData::F32(Array3::from_shape_fn(
                (2, w.height, w.width),
                |(b, r, c)| match (b, w.col + c) {
                    (0, 0) => -9999.0,
                    (0, x) => x as f32,
                    _ => (w.row + r) as f32,
                },
            )))
        }
    }

    /// Imagen de `w × h` con rectángulos `(x0, y0, x1, y1, clase)` en píxeles.
    fn image(
        w: usize,
        h: usize,
        shapes: &[(usize, usize, usize, usize, &str)],
        split: PixelSplit,
    ) -> PixelImage {
        let t = Affine::north_up(0.0, h as f64, 1.0, 1.0);
        let mut spec = RasterSpec::new(w, h, 2, DType::F32, t, Crs::Epsg(32719)).unwrap();
        spec.nodata = Some(-9999.0);
        let f: Vec<String> = shapes
            .iter()
            .map(|&(x0, y0, x1, y1, k)| {
                let (a, b) = (h - y0, h - y1);
                format!(
                    r#"{{"type":"Feature","properties":{{"clase":"{k}"}},"geometry":{{"type":"Polygon",
                    "coordinates":[[[{x0},{a}],[{x1},{a}],[{x1},{b}],[{x0},{b}],[{x0},{a}]]]}}}}"#
                )
            })
            .collect();
        let l = Layer::parse(&format!(
            r#"{{"type":"FeatureCollection","crs":{{"type":"name","properties":{{"name":"EPSG:32719"}}}},
            "features":[{}]}}"#,
            f.join(",")
        ))
        .unwrap();
        let names = ["a".to_string(), "b".to_string()];
        PixelImage {
            labels: Labels::new(&l, &spec, Some("clase"), Some(&names)).unwrap(),
            source: Arc::new(Place(spec)),
            split,
        }
    }

    fn data(images: Vec<PixelImage>, radii: &[usize], unlabeled: Unlabeled) -> PixelData {
        let f = FeatureSet::standard(2, &[], radii).unwrap();
        PixelData::new(images, f, unlabeled).unwrap()
    }

    fn sample(d: &PixelData, o: SampleOptions, limit: u64) -> (Result<SampleSet>, Arc<MemoryBudget>) {
        let budget = MemoryBudget::new(limit);
        let cache = TileCache::new(&budget, 0);
        let compute = ComputePool::inline();
        let ctx = SourceCtx {
            cache: &cache,
            compute: &compute,
            budget: &budget,
        };
        let r = block_on(sample_pixels(d, &o, &ctx, &CancelToken::new(), &|_, _| {}));
        (r, budget)
    }

    const TRAIN: SampleOptions = SampleOptions {
        split: Split::Train,
        per_class: 50,
        seed: 7,
    };
    const MIB: u64 = 1 << 20;

    #[test]
    fn features_belong_to_their_pixel_and_nothing_repeats() {
        let shapes = [(0, 0, 30, 10, "a"), (5, 12, 25, 40, "b")];
        let d = data(
            vec![image(300, 40, &shapes, PixelSplit::Whole(Split::Train))],
            &[],
            Unlabeled::Ignore,
        );
        let o = SampleOptions {
            per_class: 10_000,
            ..TRAIN
        };
        let (s, budget) = sample(&d, o, 8 * MIB);
        let s = s.unwrap();
        // La columna 0 no tiene dato: 29×10 y 20×28 píxeles.
        assert_eq!(s.counts, [290, 560]);
        assert_eq!(s.available, [290, 560]);
        assert_eq!(s.at.iter().collect::<HashSet<_>>().len(), 850);
        for ((x, y), (_, row, col)) in s.x.outer_iter().zip(&s.y).zip(&s.at) {
            assert_eq!((x[0], x[1]), (*col as f32, *row as f32));
            assert_eq!(*y, u8::from(*row >= 12));
        }
        // La muestra sigue reservada mientras vive, y nada más.
        assert!(budget.used() >= (850 * 2 * 4) as u64);
        drop(s);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn same_seed_same_sample_whatever_the_order() {
        let a = image(60, 50, &[(1, 0, 60, 25, "a")], PixelSplit::Whole(Split::Train));
        let b = image(60, 50, &[(1, 5, 60, 45, "b")], PixelSplit::Whole(Split::Train));
        let d = data(vec![a, b], &[1], Unlabeled::Ignore);
        let (one, _) = sample(&d, TRAIN, 8 * MIB);
        let (two, _) = sample(&d, TRAIN, 8 * MIB);
        let (one, two) = (one.unwrap(), two.unwrap());
        assert_eq!(one.counts, [50, 50]);
        assert_eq!((&one.x, &one.at), (&two.x, &two.at));
        let (other, _) = sample(&d, SampleOptions { seed: 8, ..TRAIN }, 8 * MIB);
        assert_ne!(one.at, other.unwrap().at);
        // Ofrecidos al revés quedan los mismos.
        let pick = |rev: bool| {
            let mut b = Best {
                cap: 20,
                heap: BinaryHeap::new(),
                x: Vec::new(),
            };
            let mut all: Vec<usize> = (0..500).collect();
            if rev {
                all.reverse();
            }
            for c in all {
                b.offer(priority(3, (0, 0, c)), (0, 0, c), [c as f32].into_iter());
            }
            for e in &b.heap {
                assert_eq!(b.x[e.slot], e.at.2 as f32);
            }
            b.heap.iter().map(|e| e.at.2).collect::<HashSet<_>>()
        };
        assert_eq!(pick(false), pick(true));
    }

    #[test]
    fn small_polygons_are_not_drowned() {
        // Uno de 10 000 píxeles y diez de 100: sin ponderar, los chicos
        // tendrían cerca del 9 % de la muestra.
        let mut shapes = vec![(1, 0, 101, 100, "a")];
        shapes.extend((0..10).map(|i| (110 + 12 * i, 0, 120 + 12 * i, 10, "a")));
        shapes.push((110, 50, 120, 60, "b"));
        let d = data(
            vec![image(240, 100, &shapes, PixelSplit::Whole(Split::Train))],
            &[],
            Unlabeled::Ignore,
        );
        let o = SampleOptions {
            per_class: 220,
            ..TRAIN
        };
        let s = sample(&d, o, 8 * MIB).0.unwrap();
        let mut by: HashMap<usize, usize> = HashMap::new();
        for ((_, _, col), y) in s.at.iter().zip(&s.y) {
            if *y == 0 {
                *by.entry(if *col < 101 { 0 } else { 1 + (col - 110) / 12 })
                    .or_default() += 1;
            }
        }
        // 11 polígonos y 220 píxeles: cerca de 20 cada uno.
        assert_eq!(by.len(), 11);
        assert!(by.values().all(|n| (8..=36).contains(n)), "{by:?}");
    }

    #[test]
    fn splits_never_share_neighbours() {
        let blocks = SpatialSplit::new(16, 0.5, 0.25, 5).unwrap();
        let shapes = [(0, 0, 100, 45, "a"), (0, 45, 100, 90, "b")];
        let radius = 2;
        let d = data(
            vec![image(100, 90, &shapes, PixelSplit::Blocks(blocks))],
            &[radius],
            Unlabeled::Ignore,
        );
        let mut seen = HashMap::new();
        for split in [Split::Train, Split::Val, Split::Test] {
            for (i, w) in d.windows(split) {
                for ((r, c), k) in d.classes_in(i, w).unwrap().indexed_iter() {
                    let used = *k != IGNORE;
                    assert!(seen.insert((w.row + r, w.col + c), (split, used)).is_none());
                }
            }
        }
        // Todos los píxeles, una vez; prueba no pierde ninguno.
        assert_eq!(seen.len(), 100 * 90);
        assert!(seen.values().all(|(s, used)| *used || *s != Split::Test));
        for s in [Split::Train, Split::Val] {
            assert!(seen.values().any(|v| *v == (s, true)), "{s:?}");
        }
        for (&(r, c), &(split, used)) in &seen {
            for y in r..(r + 2 * radius + 1).min(90) {
                for x in c.saturating_sub(2 * radius)..(c + 2 * radius + 1).min(100) {
                    let (other, too) = seen[&(y, x)];
                    assert!(!(used && too) || split == other, "({r},{c}) y ({y},{x})");
                }
            }
        }
    }

    #[test]
    fn unlabeled_is_ignored_or_background() {
        let one = |u| {
            data(
                vec![image(
                    20,
                    10,
                    &[(2, 2, 6, 6, "a"), (4, 2, 8, 6, "b")],
                    PixelSplit::Whole(Split::Train),
                )],
                &[],
                u,
            )
        };
        let w = Window::new(0, 0, 20, 10);
        let count = |d: &PixelData| {
            let m = d.classes_in(0, w).unwrap();
            [0, 1, 2, IGNORE].map(|k| m.iter().filter(|v| **v == k).count())
        };
        // Donde se pisan gana el último: a = 8, b = 16.
        assert_eq!(count(&one(Unlabeled::Ignore)), [8, 16, 0, 176]);
        assert_eq!(count(&one(Unlabeled::Background)), [176, 8, 16, 0]);
        let s = sample(&one(Unlabeled::Background), TRAIN, MIB).0.unwrap();
        assert_eq!(s.counts, [50, 8, 16]);
    }

    #[test]
    fn errors_come_before_reading_and_free_the_memory() {
        let im = |split| image(64, 64, &[(1, 1, 60, 30, "a"), (1, 31, 60, 60, "b")], split);
        let d = data(
            vec![im(PixelSplit::Whole(Split::Train))],
            &[],
            Unlabeled::Ignore,
        );
        let (r, budget) = sample(&d, TRAIN, 1024);
        assert!(matches!(r, Err(FloRastError::OutOfMemory { .. })));
        assert_eq!(budget.used(), 0);
        // Cancelado: también devuelve todo.
        let budget = MemoryBudget::new(MIB);
        let cache = TileCache::new(&budget, 0);
        let compute = ComputePool::inline();
        let ctx = SourceCtx {
            cache: &cache,
            compute: &compute,
            budget: &budget,
        };
        let cancel = CancelToken::new();
        cancel.cancel();
        let r = block_on(sample_pixels(&d, &TRAIN, &ctx, &cancel, &|_, _| {}));
        assert!(matches!(r, Err(FloRastError::Cancelled)));
        assert_eq!(budget.used(), 0);
        // Bloques demasiado chicos para el radio.
        let b = PixelSplit::Blocks(SpatialSplit::new(8, 0.6, 0.2, 0).unwrap());
        let f = FeatureSet::standard(2, &[], &[4]).unwrap();
        assert!(PixelData::new(vec![im(b)], f, Unlabeled::Ignore).is_err());
        // Sin píxeles en esa división: cuenta 0, sin error.
        let o = SampleOptions {
            split: Split::Test,
            ..TRAIN
        };
        assert_eq!(sample(&d, o, MIB).0.unwrap().counts, [0, 0]);
    }
}
