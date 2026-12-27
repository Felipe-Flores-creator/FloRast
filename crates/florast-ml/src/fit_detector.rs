// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! De rásteres RGB y etiquetas GeoJSON a un detector de objetos propio:
//! ajusta una RetinaNet que ya sabe detectar (DeepForest, u otra entrenada
//! con FloRast) a los objetos etiquetados.
//!
//! - **Qué se entrena**: la FPN y las cabezas. La ResNet-50 que extrae los
//!   rasgos queda fija; así cabe en CPU y hacen falta menos datos.
//! - **Datos**: los polígonos se convierten en cajas; la división espacial y
//!   los chips son los de la segmentación ([`crate::fit`]).
//! - **Antes y después**: se mide el modelo de partida con la misma vara. Si
//!   ninguna época lo supera, se guarda el de partida (época 0).
//! - **Un corte no pierde el trabajo**: el mejor modelo se guarda apenas
//!   aparece.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use burn::optim::{AdamConfig, GradientsParams};
use burn::tensor::{Device, Tensor, TensorData};
use florast_core::{
    CancelToken, ComputePool, FloRastError, MemoryBudget, Reservation, Result, SourceCtx, TileCache,
};
use ndarray::{Array3, Axis, Slice};
use serde::Serialize;

use crate::augment::D4;
use crate::chip::read_chip_with;
use crate::dataset::ChipRef;
use crate::detect::{DetectMetrics, DetectOptions, Detection, evaluate_boxes, resize_shape};
use crate::fit::{FitProgress, SplitOptions, check, plan};
use crate::images::{FitImage, Source, invalid, open, pixel_metres};
use crate::labels::BoxLabel;
use crate::modelfile::ModelInfo;
use crate::retinanet::{MEAN, RetinaNetModel, STD};
use crate::train::order;

/// Parte mínima de un objeto que debe verse en el chip para contarlo.
const MIN_VISIBLE: f64 = 0.3;
/// Valor que corresponde a 1,0 en las bandas (8 bits).
const SCALE: f32 = 255.0;

/// Opciones de [`fit_detector`].
#[derive(Debug, Clone)]
pub struct DetectorOptions {
    /// Pesos de partida: DeepForest o un detector de FloRast.
    pub init: PathBuf,
    /// Atributo del GeoJSON con la clase; `None` = una sola, `"objeto"`.
    pub class_property: Option<String>,
    /// Lado de los chips (píxeles); es también el parche al detectar.
    pub chip: usize,
    /// Paso entre chips de entrenamiento.
    pub stride: usize,
    /// Lado de los bloques de la división espacial (píxeles).
    pub block: usize,
    /// Fracción de bloques para validación.
    pub val_fraction: f64,
    /// Fracción de bloques para prueba.
    pub test_fraction: f64,
    /// Fracción de chips de entrenamiento sin objetos que se conservan.
    pub keep_unlabeled: f64,
    /// Lado al que se amplía cada chip antes de la red (DeepForest: 800).
    pub min_size: usize,
    /// Épocas.
    pub epochs: usize,
    /// Tasa de aprendizaje inicial de Adam (decae con un coseno).
    pub lr: f64,
    /// IoU desde el que una detección cuenta como acierto al medir.
    pub iou: f32,
    /// Semilla de la división, los pesos nuevos, el orden y los aumentos.
    pub seed: u64,
}

/// Resultado de una época.
#[derive(Debug, Clone, Serialize)]
pub struct DetectorEpoch {
    /// Época (desde 1; 0 = el modelo de partida, sin entrenar).
    pub epoch: usize,
    /// Pérdida media de entrenamiento (`None` en la época 0).
    pub train_loss: Option<f64>,
    /// Calidad en los chips de validación, si los hay.
    pub val: Option<DetectMetrics>,
    /// Segundos.
    pub seconds: f64,
}

/// Resultado de [`fit_detector`].
#[derive(Debug, Clone)]
pub struct DetectorReport {
    /// Metadatos del modelo guardado.
    pub info: ModelInfo,
    /// Época del modelo guardado (0 = el de partida, si nada lo mejoró).
    pub epoch: usize,
    /// Cada época, empezando por la 0.
    pub epochs: Vec<DetectorEpoch>,
    /// Chips de entrenamiento, validación y prueba.
    pub chips: [usize; 3],
    /// Calidad del modelo de partida en los chips de prueba, si los hay.
    pub test_before: Option<DetectMetrics>,
    /// Calidad del modelo guardado en los mismos chips.
    pub test: Option<DetectMetrics>,
}

/// Metadatos de los pesos de un detector: los que trae el archivo, o los de
/// DeepForest (una clase, llamada `label`) si no trae.
pub fn detector_info(path: &Path, label: &str) -> Result<ModelInfo> {
    match ModelInfo::read(path) {
        Ok(i) if i.arch == "retinanet" => Ok(i),
        Ok(i) => Err(invalid(format!(
            "'{}' es un modelo de segmentación ({}), no un detector",
            path.display(),
            i.arch
        ))),
        // Un safetensors sin metadatos de FloRast.
        Err(FloRastError::InvalidInput(_)) => Ok(info(vec![label.into()], 400, 800, None)),
        Err(e) => Err(e),
    }
}

fn info(classes: Vec<String>, tile: usize, min_size: usize, pixel_size: Option<f64>) -> ModelInfo {
    ModelInfo {
        arch: "retinanet".into(),
        version: 1,
        in_channels: 3,
        classes,
        base: 0,
        depth: 0,
        resnet: Some(50),
        mean: MEAN.map(|v| v * SCALE).into(),
        std: STD.map(|v| v * SCALE).into(),
        pixel_size,
        tile: Some(tile),
        min_size: Some(min_size),
        classic: None,
    }
}

/// Lo que se usa para leer chips y medir.
struct Data<'a> {
    sources: &'a [Source],
    rt: &'a tokio::runtime::Handle,
    budget: &'a Arc<MemoryBudget>,
    cancel: &'a CancelToken,
    opts: DetectOptions,
    classes: usize,
    iou: f32,
}

impl Data<'_> {
    /// Imagen RGB del chip y sus cajas.
    fn read(&self, item: &(usize, ChipRef)) -> Result<(Array3<f32>, Vec<BoxLabel>)> {
        let (src, labels) = self
            .sources
            .get(item.0)
            .ok_or_else(|| FloRastError::internal("fuente fuera de rango"))?;
        let cache = TileCache::new(self.budget, 0);
        let compute = ComputePool::inline();
        let ctx = SourceCtx {
            cache: &cache,
            compute: &compute,
            budget: self.budget,
        };
        let w = item.1.window;
        // Como al detectar: el nodata de una foto de 8 bits suele ser blanco.
        let chip = self
            .rt
            .block_on(read_chip_with(src.as_ref(), w, &ctx, self.cancel, false))?;
        let rgb = chip.image.slice_axis(Axis(0), Slice::from(0..3usize)).to_owned();
        Ok((rgb, labels.boxes(w, MIN_VISIBLE)))
    }

    /// Mide `m` en los chips `items`; `None` si no hay.
    fn measure(&self, m: &RetinaNetModel, items: &[(usize, ChipRef)]) -> Result<Option<DetectMetrics>> {
        if items.is_empty() {
            return Ok(None);
        }
        let mut all = Vec::with_capacity(items.len());
        for it in items {
            self.cancel.check()?;
            let (img, boxes) = self.read(it)?;
            let truth = boxes
                .iter()
                .map(|b| Detection {
                    x0: b.x0,
                    y0: b.y0,
                    x1: b.x1,
                    y1: b.y1,
                    score: 1.0,
                    class: usize::from(b.class).saturating_sub(1),
                })
                .collect();
            all.push((m.detect(img.view(), &self.opts)?, truth));
        }
        Ok(Some(evaluate_boxes(&all, self.classes, self.iou)))
    }
}

fn scalar(t: Tensor<1>) -> Result<f64> {
    t.into_data()
        .try_into_vec::<f32>()
        .map_err(|e| FloRastError::internal(format!("pérdida: {e:?}")))?
        .first()
        .map(|v| f64::from(*v))
        .ok_or_else(|| FloRastError::internal("pérdida vacía"))
}

/// Entrena un detector y lo guarda en `output` (`.safetensors`, listo para
/// [`RetinaNetModel::load_safetensors`]). Solo rásteres RGB de 8 bits.
///
/// Bloquea hasta terminar: llámelo desde un hilo propio que no sea del
/// runtime `rt`. Toda la memoria sale de `budget`; `cancel` lo detiene antes
/// del chip siguiente.
pub fn fit_detector(
    images: &[FitImage],
    output: &Path,
    o: &DetectorOptions,
    rt: &tokio::runtime::Handle,
    budget: &Arc<MemoryBudget>,
    cancel: &CancelToken,
    report: &dyn Fn(FitProgress<'_>),
) -> Result<DetectorReport> {
    let split = SplitOptions {
        chip: o.chip,
        stride: o.stride,
        block: o.block,
        val_fraction: o.val_fraction,
        test_fraction: o.test_fraction,
        keep_unlabeled: o.keep_unlabeled,
        seed: o.seed,
    };
    check(images, output, &split, o.lr)?;
    if o.epochs == 0 || o.min_size < 32 || !(o.iou > 0.0 && o.iou <= 1.0) {
        return Err(invalid(
            "se necesitan épocas ≥ 1, `min_size` ≥ 32 y un IoU entre 0 y 1",
        ));
    }
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    };
    if same(&o.init, output) {
        return Err(invalid(
            "el modelo de salida es el mismo archivo que el de partida: elija otro nombre",
        ));
    }
    let start = detector_info(&o.init, "arbol")?;

    report(FitProgress::Stage("apertura de archivos"));
    let (sources, names) = open(images, o.class_property.as_deref(), rt, cancel)?;
    if let Some((s, _)) = sources.first()
        && (s.spec().bands < 3 || s.spec().dtype != florast_core::DType::U8)
    {
        return Err(invalid(
            "el detector necesita imágenes RGB de 8 bits (bandas 1, 2 y 3)",
        ));
    }
    let [tr, va, te] = plan(&sources, images, &split)?;
    let chips = [tr.len(), va.len(), te.len()];
    let classes = names.len();
    let info = info(
        names,
        o.chip,
        o.min_size,
        sources.first().and_then(|(s, _)| pixel_metres(s.as_ref())),
    );
    let opts = DetectOptions {
        min_size: o.min_size,
        max_size: DetectOptions::default().max_size.max(o.min_size),
        patch: o.chip,
        ..Default::default()
    };

    // Pesos (red y copia de inferencia), más gradientes y momentos de Adam de
    // lo que se entrena, más las activaciones de un chip.
    report(FitProgress::Stage("modelo"));
    let weights = std::fs::metadata(&o.init)
        .map_err(|e| FloRastError::io(&o.init, e))?
        .len();
    let (h, w) = resize_shape(o.chip, o.chip, opts.min_size, opts.max_size);
    let need = 4 * weights
        + RetinaNetModel::train_scratch_bytes(h.div_ceil(32) * 32, w.div_ceil(32) * 32);
    budget.check_fits(need, "el entrenamiento del detector")?;
    let _memory: Reservation =
        budget
            .try_reserve(need)
            .ok_or_else(|| FloRastError::OutOfMemory {
                needed: need,
                context: "el entrenamiento del detector: baje `min_size` o aumente el límite"
                    .into(),
            })?;
    let (mut model, new_classes) = RetinaNetModel::load_for_training(classes, &o.init, o.seed)?;
    let frozen = model.to_inference();
    let data = Data {
        sources: &sources,
        rt,
        budget,
        cancel,
        opts,
        classes,
        iou: o.iou,
    };

    // El modelo de partida solo sirve de comparación si ya conoce las clases.
    report(FitProgress::Stage("medición del modelo de partida"));
    let t0 = Instant::now();
    let val = data.measure(&frozen, &va)?;
    let test_before = data.measure(&frozen, &te)?;
    let mut epochs = vec![DetectorEpoch {
        epoch: 0,
        train_loss: None,
        val,
        seconds: t0.elapsed().as_secs_f64(),
    }];
    report(FitProgress::DetectorEpoch(&epochs[0]));
    let score = |m: &Option<DetectMetrics>| m.as_ref().and_then(|m| m.map);
    let mut best = (0, score(&val));
    let usable = !new_classes && start.classes.len() == classes;
    if usable {
        model.save_safetensors(output, &info)?;
    }

    report(FitProgress::Stage("entrenamiento"));
    let mut optim = AdamConfig::new().init();
    let total = o.epochs.saturating_mul(tr.len());
    let mut seen = 0;
    for epoch in 1..=o.epochs {
        let t0 = Instant::now();
        let lr = if o.epochs > 1 {
            let t = (epoch - 1) as f64 / (o.epochs - 1) as f64;
            let min = o.lr / 100.0;
            min + 0.5 * (o.lr - min) * (1.0 + (std::f64::consts::PI * t).cos())
        } else {
            o.lr
        };
        let mut sum = 0.0;
        for i in order(tr.len(), o.seed, epoch as u64) {
            cancel.check()?;
            let (img, boxes) = data.read(&tr[i])?;
            let d = D4::sample(o.seed, epoch as u64, tr[i].1.index as u64 ^ ((tr[i].0 as u64) << 40));
            let img = d.apply3(img.view())?;
            let boxes = d.apply_boxes(o.chip, &boxes);
            let (x, (oh, ow)) = RetinaNetModel::preprocess(img.view(), &data.opts)?;
            let (_, ph, pw) = x.dim();
            let (sy, sx) = (oh as f32 / o.chip as f32, ow as f32 / o.chip as f32);
            let boxes: Vec<([f32; 4], usize)> = boxes
                .iter()
                .map(|b| {
                    let c = usize::from(b.class).saturating_sub(1);
                    ([b.x0 * sx, b.y0 * sy, b.x1 * sx, b.y1 * sy], c)
                })
                .filter(|(b, _)| b[2] > b[0] && b[3] > b[1])
                .collect();
            let x = Tensor::<4>::from_data(
                TensorData::new(x.iter().copied().collect::<Vec<f32>>(), [1, 3, ph, pw]),
                &Device::flex(),
            );
            let (class, bbox) = model.loss(frozen.features(x), (ph, pw), &boxes)?;
            let loss = class + bbox;
            let value = scalar(loss.clone())?;
            if !value.is_finite() {
                return Err(FloRastError::internal(format!(
                    "la pérdida dejó de ser finita en la época {epoch}: baje la tasa de aprendizaje"
                )));
            }
            let grads = GradientsParams::from_grads(loss.backward(), model.net());
            let net = optim.step(lr, model.net().clone(), grads);
            model.set_net(net);
            sum += value;
            seen += 1;
            report(FitProgress::Chips(seen, total));
        }
        let e = DetectorEpoch {
            epoch,
            train_loss: Some(sum / tr.len() as f64),
            val: data.measure(&model.to_inference(), &va)?,
            seconds: t0.elapsed().as_secs_f64(),
        };
        report(FitProgress::DetectorEpoch(&e));
        // Sin validación se guarda la última época; con ella, solo lo que
        // mejora de verdad.
        let better = match (score(&e.val), best.1) {
            (Some(v), Some(b)) => v > b,
            _ => true,
        };
        if better || (best.0 == 0 && !usable) {
            model.save_safetensors(output, &info)?;
            best = (epoch, score(&e.val));
        }
        epochs.push(e);
    }
    drop((model, optim, frozen));

    let test = if te.is_empty() {
        None
    } else {
        report(FitProgress::Stage("prueba"));
        let saved = RetinaNetModel::load_safetensors(classes, output)?;
        data.measure(&saved, &te)?
    };
    Ok(DetectorReport {
        info,
        epoch: best.0,
        epochs,
        chips,
        test_before,
        test,
    })
}
