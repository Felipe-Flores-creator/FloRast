//! De rásteres y etiquetas GeoJSON a un modelo de segmentación listo para
//! usar: abre los archivos, arma los chips y su división espacial, calcula la
//! normalización, entrena ([`crate::train()`]), guarda el mejor modelo y lo
//! mide en los chips de prueba.
//!
//! - **División**: o se indica por imagen (entrenamiento, validación o
//!   prueba), o se sortea por bloques dentro de cada imagen
//!   ([`SpatialSplit`]); en ningún caso dos divisiones comparten píxeles.
//! - **Clase 0** = `"fondo"` (todo lo que ningún polígono cubre).
//! - **Un corte no pierde el trabajo**: el modelo se guarda cada vez que
//!   mejora la validación (o en cada época, si no hay validación).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use burn::tensor::Device;
use florast_core::{
    BlockSource, CancelToken, ComputePool, Crs, FloRastError, MemoryBudget, Result, SourceCtx,
    TileCache,
};
use florast_io::{CogSource, StoreOptions};
use florast_vector::Layer;

use crate::chip::read_chip;
use crate::dataset::{ChipRef, DatasetOptions, plan_dataset};
use crate::grid::ChipGrid;
use crate::labels::{Labels, class_values};
use crate::metrics::ClassMetrics;
use crate::model::{SegModel, SegNet};
use crate::modelfile::ModelInfo;
use crate::resunet::{ResUNetConfig, ResUNetModel};
use crate::split::{SpatialSplit, Split};
use crate::train::{ChipSamples, EpochReport, Sample, Samples, TrainOptions, evaluate, train};
use crate::unet::{UNetConfig, UNetModel};

/// Nombre de la clase 0.
const BACKGROUND: &str = "fondo";

/// Una imagen con sus etiquetas.
#[derive(Debug, Clone)]
pub struct FitImage {
    /// Ráster (ruta local o URL).
    pub raster: String,
    /// Polígonos etiquetados (GeoJSON).
    pub labels: PathBuf,
    /// División de la imagen entera; `None` = repartirla por bloques.
    pub split: Option<Split>,
}

/// Cómo se cortan las imágenes en chips y se reparten.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SplitOptions {
    pub chip: usize,
    pub stride: usize,
    pub block: usize,
    pub val_fraction: f64,
    pub test_fraction: f64,
    pub keep_unlabeled: f64,
    pub seed: u64,
}

/// Arquitectura de la red.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    /// U-Net simple.
    UNet {
        /// Canales del primer nivel.
        base: usize,
        /// Niveles.
        depth: usize,
    },
    /// U-Net con encoder ResNet (18 o 34).
    ResUNet(usize),
}

/// Opciones de [`fit_segmenter`].
#[derive(Debug, Clone)]
pub struct FitOptions {
    /// Red.
    pub arch: Arch,
    /// Atributo del GeoJSON con la clase; `None` = una sola clase, `"objeto"`.
    pub class_property: Option<String>,
    /// Pesos de partida: un modelo FloRast de la misma forma (ajuste fino; se
    /// conserva su normalización) o un encoder ResNet de torchvision
    /// exportado con prefijo `encoder.`.
    pub init: Option<PathBuf>,
    /// Lado de los chips (píxeles).
    pub chip: usize,
    /// Paso entre chips de entrenamiento.
    pub stride: usize,
    /// Lado de los bloques de la división espacial (píxeles).
    pub block: usize,
    /// Fracción de bloques para validación.
    pub val_fraction: f64,
    /// Fracción de bloques para prueba.
    pub test_fraction: f64,
    /// Fracción de chips de entrenamiento sin etiquetas que se conservan.
    pub keep_unlabeled: f64,
    /// Épocas.
    pub epochs: usize,
    /// Chips por lote.
    pub batch: usize,
    /// Tasa de aprendizaje inicial (decae con un coseno).
    pub lr: f64,
    /// Peso de cada clase en la pérdida, el fondo primero.
    pub class_weights: Option<Vec<f32>>,
    /// Semilla de la división, el orden y los aumentos.
    pub seed: u64,
}

impl FitOptions {
    fn split(&self) -> SplitOptions {
        SplitOptions {
            chip: self.chip,
            stride: self.stride,
            block: self.block,
            val_fraction: self.val_fraction,
            test_fraction: self.test_fraction,
            keep_unlabeled: self.keep_unlabeled,
            seed: self.seed,
        }
    }
}

/// Avance del entrenamiento.
#[derive(Debug, Clone, Copy)]
pub enum FitProgress<'a> {
    /// Empezó una etapa.
    Stage(&'static str),
    /// Chips de entrenamiento ya vistos, de un total de épocas × chips.
    Chips(usize, usize),
    /// Terminó una época de segmentación.
    Epoch(&'a EpochReport),
    /// Terminó una época del detector.
    DetectorEpoch(&'a crate::fit_detector::DetectorEpoch),
}

/// Resultado de [`fit_segmenter`].
#[derive(Debug, Clone)]
pub struct FitReport {
    /// Metadatos del modelo guardado.
    pub info: ModelInfo,
    /// Época del modelo guardado (desde 1).
    pub epoch: usize,
    /// Informe de cada época.
    pub epochs: Vec<EpochReport>,
    /// Chips de entrenamiento, validación y prueba.
    pub chips: [usize; 3],
    /// Métricas por clase en los chips de prueba, si los hay.
    pub test: Option<Vec<ClassMetrics>>,
}

pub(crate) fn invalid(m: impl Into<String>) -> FloRastError {
    FloRastError::InvalidInput(m.into())
}

/// Tamaño de píxel en metros, si se sabe que el sistema es UTM WGS 84.
pub(crate) fn pixel_metres(src: &dyn BlockSource) -> Option<f64> {
    match src.spec().crs {
        Crs::Epsg(32601..=32660 | 32701..=32760) => Some(src.spec().transform.0[1].abs()),
        _ => None,
    }
}

/// Imagen abierta con sus etiquetas.
pub(crate) type Source = (Arc<dyn BlockSource>, Labels);

/// Chips de cada división, como (imagen, chip).
pub(crate) type Plan = [Vec<(usize, ChipRef)>; 3];

pub(crate) fn plan(sources: &[Source], images: &[FitImage], o: &SplitOptions) -> Result<Plan> {
    let mut out: Plan = [Vec::new(), Vec::new(), Vec::new()];
    for (i, ((src, labels), im)) in sources.iter().zip(images).enumerate() {
        let s = src.spec();
        // Un solo bloque del tamaño de la imagen = la imagen entera va a una
        // división.
        let split = match im.split {
            Some(sp) => {
                let f = |x| if sp == x { 1.0 } else { 0.0 };
                SpatialSplit::new(
                    s.width.max(s.height),
                    f(Split::Train),
                    f(Split::Val),
                    o.seed,
                )?
            }
            None => SpatialSplit::new(
                o.block,
                (1.0 - o.val_fraction - o.test_fraction).max(0.0),
                o.val_fraction,
                // Que dos imágenes iguales en tamaño no repitan el sorteo.
                o.seed.wrapping_add(i as u64),
            )?,
        };
        let mut add = |stride, keep_unlabeled, want: fn(Split) -> bool| -> Result<()> {
            let grid = ChipGrid::new(s.width, s.height, o.chip, stride)?;
            let opts = DatasetOptions {
                keep_unlabeled,
                seed: o.seed,
            };
            for c in plan_dataset(&grid, labels, &split, opts)? {
                if want(c.split) {
                    out[c.split as usize].push((i, c));
                }
            }
            Ok(())
        };
        add(o.stride, o.keep_unlabeled, |s| s == Split::Train)?;
        // Validación y prueba: sin solape y con todo el fondo, para que las
        // métricas no salgan infladas.
        add(o.chip, 1.0, |s| s != Split::Train)?;
    }
    let explicit = images.iter().all(|i| i.split.is_some());
    let missing = |what: &str| {
        invalid(format!(
            "no quedó ningún chip de {what}: use más imágenes, un `block` menor (múltiplo \
             de `chip`) u otra semilla, o indique la división de cada imagen"
        ))
    };
    if out[0].is_empty() {
        return Err(missing("entrenamiento"));
    }
    if !explicit && o.val_fraction > 0.0 && out[1].is_empty() {
        return Err(missing("validación"));
    }
    if !explicit && o.test_fraction > 0.0 && out[2].is_empty() {
        return Err(missing("prueba"));
    }
    Ok(out)
}

/// Media y desviación de cada banda en los chips de entrenamiento.
fn normalization(
    sources: &[Source],
    items: &[(usize, ChipRef)],
    bands: usize,
    rt: &tokio::runtime::Handle,
    budget: &Arc<MemoryBudget>,
    cancel: &CancelToken,
) -> Result<(Vec<f32>, Vec<f32>)> {
    let cache = TileCache::new(budget, 0);
    let compute = ComputePool::inline();
    let ctx = SourceCtx {
        cache: &cache,
        compute: &compute,
        budget,
    };
    // Welford: estable aunque los valores sean grandes y casi iguales.
    let mut acc = vec![(0u64, 0f64, 0f64); bands];
    for (i, chip) in items {
        let Some((src, _)) = sources.get(*i) else {
            continue;
        };
        let c = rt.block_on(read_chip(src.as_ref(), chip.window, &ctx, cancel))?;
        for (a, band) in acc.iter_mut().zip(c.image.outer_iter()) {
            for v in band.iter().filter(|v| v.is_finite()) {
                let x = f64::from(*v);
                a.0 += 1;
                let d = x - a.1;
                a.1 += d / a.0 as f64;
                a.2 += d * (x - a.1);
            }
        }
    }
    if let Some(b) = acc.iter().position(|a| a.0 == 0) {
        return Err(invalid(format!(
            "la banda {} no tiene ningún píxel con dato en los chips de entrenamiento",
            b + 1
        )));
    }
    Ok(acc
        .iter()
        .map(|a| {
            let sd = (a.2 / a.0 as f64).sqrt();
            // Una banda constante no aporta: desviación 1 para no dividir por 0.
            (a.1 as f32, if sd > 1e-6 { sd as f32 } else { 1.0 })
        })
        .unzip())
}

/// Cuenta los chips que pide el entrenamiento.
struct Counted<'a> {
    inner: &'a ChipSamples,
    seen: AtomicUsize,
    total: usize,
    report: &'a dyn Fn(FitProgress<'_>),
}

impl Samples for Counted<'_> {
    fn len(&self) -> usize {
        self.inner.len()
    }

    fn get(&self, i: usize, epoch: u64, augment: bool) -> Result<Sample> {
        let s = self.inner.get(i, epoch, augment)?;
        let n = self.seen.fetch_add(1, Ordering::Relaxed) + 1;
        (self.report)(FitProgress::Chips(n, self.total));
        Ok(s)
    }
}

struct Data {
    train: ChipSamples,
    val: ChipSamples,
    test: ChipSamples,
}

/// Lo que comparten las dos arquitecturas al entrenar.
struct Run<'a> {
    o: &'a FitOptions,
    data: &'a Data,
    info: &'a ModelInfo,
    /// Con qué pesos partir: `Some(true)` = todos, `Some(false)` = el encoder.
    init_all: Option<bool>,
    output: &'a Path,
    budget: &'a Arc<MemoryBudget>,
    cancel: &'a CancelToken,
    report: &'a dyn Fn(FitProgress<'_>),
}

type Fitted = (usize, Vec<EpochReport>, Option<Vec<ClassMetrics>>);

fn run<N: SegNet>(mut model: SegModel<N>, r: &Run<'_>) -> Result<Fitted> {
    if let (Some(path), Some(all)) = (&r.o.init, r.init_all) {
        model.load_weights(path, (!all).then_some("encoder."))?;
    }
    let opts = TrainOptions {
        tile: r.o.chip,
        epochs: r.o.epochs,
        batch: r.o.batch,
        lr: r.o.lr,
        seed: r.o.seed,
        class_weights: r.o.class_weights.clone(),
        augment: true,
        cosine: true,
        keep_best: true,
    };
    let counted = Counted {
        inner: &r.data.train,
        seen: AtomicUsize::new(0),
        total: r.o.epochs.saturating_mul(r.data.train.len()),
        report: r.report,
    };
    (r.report)(FitProgress::Stage("entrenamiento"));
    // Mismo criterio que `keep_best`: solo una mejora estricta reemplaza.
    let mut best: Option<f64> = None;
    let t = train(
        model,
        &counted,
        Some(&r.data.val as &dyn Samples),
        &opts,
        r.budget,
        r.cancel,
        |e, m| {
            (r.report)(FitProgress::Epoch(e));
            let save = match (e.val_mean_iou, best) {
                (Some(v), Some(b)) => v > b,
                _ => true,
            };
            if save {
                best = e.val_mean_iou;
                m.to_inference().save_safetensors(r.output, r.info)?;
            }
            Ok(())
        },
    )?;
    let test = if r.data.test.is_empty() {
        None
    } else {
        (r.report)(FitProgress::Stage("prueba"));
        let c = evaluate(&t.model, &r.data.test, r.cancel)?;
        Some((0..r.info.classes.len()).map(|k| c.class(k)).collect())
    };
    Ok((t.epoch, t.reports, test))
}

/// Errores de uso, antes de abrir nada: entrenar toma mucho rato.
pub(crate) fn check(images: &[FitImage], output: &Path, o: &SplitOptions, lr: f64) -> Result<()> {
    let given = images.iter().filter(|i| i.split.is_some()).count();
    if images.is_empty() || (given != 0 && given != images.len()) {
        return Err(invalid(
            "se necesita al menos una imagen, y la división se indica en todas o en ninguna",
        ));
    }
    if o.chip == 0 || (given == 0 && (o.block < o.chip || !o.block.is_multiple_of(o.chip))) {
        return Err(invalid(format!(
            "`block` ({}) debe ser múltiplo de `chip` ({})",
            o.block, o.chip
        )));
    }
    if !(lr.is_finite() && lr > 0.0) {
        return Err(invalid(format!("tasa de aprendizaje inválida: {lr}")));
    }
    let dir = output.parent().filter(|p| !p.as_os_str().is_empty());
    if output.is_dir() || dir.is_some_and(|d| !d.is_dir()) {
        return Err(invalid(format!(
            "no se puede escribir el modelo en '{}': la carpeta no existe o es una carpeta",
            output.display()
        )));
    }
    Ok(())
}

/// Abre los rásteres con sus etiquetas y devuelve también los nombres de las
/// clases (sin fondo): una sola lista, en orden alfabético, para todas las
/// imágenes. Sin `property` hay una clase, `"objeto"`.
pub(crate) fn open(
    images: &[FitImage],
    property: Option<&str>,
    rt: &tokio::runtime::Handle,
    cancel: &CancelToken,
) -> Result<(Vec<Source>, Vec<String>)> {
    let mut opened: Vec<(Arc<dyn BlockSource>, Layer)> = Vec::with_capacity(images.len());
    let mut names: Vec<String> = Vec::new();
    for im in images {
        cancel.check()?;
        let layer = Layer::read(&im.labels)?;
        if let Some(p) = property {
            names.extend(class_values(&layer, p)?);
        }
        let src = rt.block_on(CogSource::open(&im.raster, &StoreOptions::default()))?;
        opened.push((Arc::new(src), layer));
    }
    names.sort();
    names.dedup();
    let sources = opened
        .into_iter()
        .map(|(src, layer)| {
            let l = Labels::new(&layer, src.spec(), property, property.map(|_| &names[..]))?;
            Ok((src, l))
        })
        .collect::<Result<Vec<_>>>()?;
    let bands = sources.first().map_or(0, |(s, _)| s.spec().bands);
    if let Some((_, im)) = sources
        .iter()
        .zip(images)
        .find(|((s, _), _)| s.spec().bands != bands)
    {
        return Err(invalid(format!(
            "'{}' no tiene {bands} bandas, como la primera imagen",
            im.raster
        )));
    }
    if property.is_none() {
        names = vec!["objeto".into()];
    }
    Ok((sources, names))
}

/// Entrena un modelo de segmentación y lo guarda en `output`
/// (`.safetensors`, listo para [`crate::prepare_segment`]).
///
/// Bloquea hasta terminar: llámelo desde un hilo propio que no sea del
/// runtime `rt`. Toda la memoria sale de `budget`; `cancel` lo detiene antes
/// del lote siguiente.
pub fn fit_segmenter(
    images: &[FitImage],
    output: &Path,
    o: &FitOptions,
    rt: &tokio::runtime::Handle,
    budget: &Arc<MemoryBudget>,
    cancel: &CancelToken,
    report: &dyn Fn(FitProgress<'_>),
) -> Result<FitReport> {
    check(images, output, &o.split(), o.lr)?;
    report(FitProgress::Stage("apertura de archivos"));
    let property = o.class_property.as_deref();
    let (sources, names) = open(images, property, rt, cancel)?;
    let bands = sources.first().map_or(0, |(s, _)| s.spec().bands);
    let mut classes = vec![BACKGROUND.to_string()];
    classes.extend(names);

    let [tr, va, te] = plan(&sources, images, &o.split())?;
    let chips = [tr.len(), va.len(), te.len()];

    // Pesos de partida: un modelo FloRast trae metadatos; un encoder, no.
    let previous = match &o.init {
        None => None,
        Some(p) => match ModelInfo::read(p) {
            Ok(i) => Some(i),
            Err(FloRastError::InvalidInput(_)) if matches!(o.arch, Arch::ResUNet(_)) => None,
            Err(e) => return Err(e),
        },
    };
    let (arch, base, depth, resnet) = match o.arch {
        Arch::UNet { base, depth } => ("unet", base, depth, None),
        Arch::ResUNet(n) => ("resunet", 0, 0, Some(n)),
    };
    let (mean, std) = match &previous {
        Some(p) => {
            if (p.arch.as_str(), p.base, p.depth, p.resnet) != (arch, base, depth, resnet)
                || p.in_channels != bands
                || p.classes != classes
            {
                return Err(invalid(format!(
                    "el modelo de partida es {} con {} bandas y clases {:?}, y se pide {arch} \
                     con {bands} bandas y clases {classes:?}: la forma y las clases deben \
                     coincidir",
                    p.arch, p.in_channels, p.classes
                )));
            }
            (p.mean.clone(), p.std.clone())
        }
        None => {
            report(FitProgress::Stage("normalización"));
            normalization(&sources, &tr, bands, rt, budget, cancel)?
        }
    };
    let info = ModelInfo {
        arch: arch.into(),
        version: 1,
        in_channels: bands,
        classes,
        base,
        depth,
        resnet,
        mean: mean.clone(),
        std: std.clone(),
        pixel_size: sources.first().and_then(|(s, _)| pixel_metres(s.as_ref())),
        tile: Some(o.chip),
        min_size: None,
    };
    let samples = |items| {
        ChipSamples::new(
            sources.clone(),
            items,
            mean.clone(),
            std.clone(),
            o.seed,
            rt.clone(),
            Arc::clone(budget),
        )
    };
    let data = Data {
        train: samples(tr)?,
        val: samples(va)?,
        test: samples(te)?,
    };
    let r = Run {
        o,
        data: &data,
        info: &info,
        init_all: o.init.as_ref().map(|_| previous.is_some()),
        output,
        budget,
        cancel,
        report,
    };
    let device = Device::flex().autodiff();
    let k = info.classes.len();
    let (epoch, epochs, test) = match o.arch {
        Arch::UNet { base, depth } => {
            let cfg = UNetConfig {
                in_channels: bands,
                classes: k,
                base,
                depth,
            };
            run(UNetModel::on_device(cfg, device)?, &r)?
        }
        Arch::ResUNet(resnet) => {
            let cfg = ResUNetConfig {
                in_channels: bands,
                classes: k,
                resnet,
            };
            run(ResUNetModel::on_device(cfg, device)?, &r)?
        }
    };
    Ok(FitReport {
        info,
        epoch,
        epochs,
        chips,
        test,
    })
}
