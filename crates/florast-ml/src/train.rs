// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Entrenamiento (y ajuste fino) de redes de segmentación ([`SegNet`]) en
//! Rust, en CPU.
//!
//! - **Datos en streaming**: las muestras se piden una por una a un
//!   [`Samples`] (p. ej. [`ChipSamples`], que lee chips de rásteres con
//!   etiquetas GeoJSON); nunca se carga el dataset entero.
//! - **Orden determinista**: cada época baraja con (semilla, época); los
//!   aumentos D4 dependen de (semilla, época, índice).
//! - **Pérdida**: entropía cruzada por píxel, con pesos por clase opcionales;
//!   los píxeles `IGNORE` (255) no cuentan.
//! - **Memoria declarada**: antes de empezar se reserva en el presupuesto
//!   la cota de [`train_bytes`] (pesos, gradientes, momentos de Adam y
//!   activaciones del lote). Si no cabe, error con el lote máximo que sí cabe.
//! - **Tasa de aprendizaje** constante o con decaimiento coseno.
//! - **Mejor época**: con validación, se devuelve la red de la época con
//!   mayor IoU medio de validación (no la última).
//! - **Cancelación** entre lotes; **progreso** y puntos de control por
//!   época a través de `on_epoch`.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use burn::optim::{AdamConfig, GradientsParams};
use burn::tensor::activation::log_softmax;
use burn::tensor::{Device, Tensor, TensorData};
use florast_core::{
    BlockSource, CancelToken, ComputePool, FloRastError, MemoryBudget, Reservation, Result,
    SourceCtx, TileCache,
};
use ndarray::{Array2, Array3};
use serde::Serialize;

use crate::augment::D4;
use crate::chip::read_chip;
use crate::dataset::ChipRef;
use crate::labels::Labels;
use crate::metrics::{ClassMetrics, Confusion, IGNORE};
use crate::segment::Segmenter;
use crate::split::mix;
use crate::model::{SegModel, SegNet};
use crate::unet::UNetConfig;

/// Una muestra: imagen normalizada `(bandas, T, T)` y máscara `(T, T)`
/// (clase `0..k`, o `IGNORE`).
#[derive(Debug, Clone)]
pub struct Sample {
    /// Imagen normalizada (sin NaN).
    pub image: Array3<f32>,
    /// Clase por píxel.
    pub mask: Array2<u8>,
}

/// Fuente de muestras (en streaming).
pub trait Samples {
    /// Número de muestras.
    fn len(&self) -> usize;
    /// `true` si no hay muestras.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Muestra `i` de la época `epoch` (`augment` = aplicar aumentos).
    fn get(&self, i: usize, epoch: u64, augment: bool) -> Result<Sample>;
}

/// Opciones del entrenamiento.
#[derive(Debug, Clone)]
pub struct TrainOptions {
    /// Lado de las muestras (píxeles).
    pub tile: usize,
    /// Épocas.
    pub epochs: usize,
    /// Muestras por lote.
    pub batch: usize,
    /// Tasa de aprendizaje de Adam.
    pub lr: f64,
    /// Semilla (orden y aumentos).
    pub seed: u64,
    /// Peso de cada clase en la pérdida (por defecto todas 1).
    pub class_weights: Option<Vec<f32>>,
    /// Aumentos D4 en entrenamiento.
    pub augment: bool,
    /// Decaimiento coseno de `lr` hasta `lr / 100` en la última época.
    pub cosine: bool,
    /// Devolver la red de la época con mejor IoU medio de validación.
    pub keep_best: bool,
}

/// Resultado del entrenamiento.
#[derive(Debug)]
pub struct Trained<N: SegNet> {
    /// Red lista para inferir (la mejor época si `keep_best` y hay
    /// validación; si no, la última).
    pub model: SegModel<N>,
    /// Informe de cada época.
    pub reports: Vec<EpochReport>,
    /// Época de `model` (desde 1).
    pub epoch: usize,
}

/// Resultado de una época.
#[derive(Debug, Clone, Serialize)]
pub struct EpochReport {
    /// Época (desde 1).
    pub epoch: usize,
    /// Pérdida media de entrenamiento.
    pub train_loss: f64,
    /// Métricas de validación por clase, si hay validación.
    pub val: Option<Vec<ClassMetrics>>,
    /// IoU medio de validación.
    pub val_mean_iou: Option<f64>,
    /// Exactitud de validación.
    pub val_accuracy: Option<f64>,
    /// Segundos de la época.
    pub seconds: f64,
}

/// Números guardados por la U-Net `cfg`: parámetros entrenables más las
/// estadísticas de BatchNorm (media y varianza).
pub fn num_params(cfg: &UNetConfig) -> u64 {
    // Dos convoluciones 3×3 y dos BatchNorm (gamma, beta, media, varianza).
    let dc = |cin: u64, cout: u64| 9 * cin * cout + 9 * cout * cout + 8 * cout;
    let ch = |l: usize| (cfg.base << l) as u64;
    let mut n = 0;
    for l in 0..=cfg.depth {
        let cin = if l == 0 {
            cfg.in_channels as u64
        } else {
            ch(l - 1)
        };
        n += dc(cin, ch(l));
    }
    for l in 0..cfg.depth {
        n += dc(ch(l + 1) + ch(l), ch(l));
    }
    n + ch(0) * cfg.classes as u64 + cfg.classes as u64
}

/// Bytes fijos del entrenamiento de una red de `params` parámetros: pesos,
/// gradientes, dos momentos de Adam y la copia de la mejor época (5 copias),
/// más 1 de margen para las estadísticas de BatchNorm.
fn fixed_bytes(params: u64) -> u64 {
    4 * 6 * params
}

/// Cota de memoria del entrenamiento (bytes) de una red de `params`
/// parámetros cuya inferencia de una tesela usa `scratch` bytes, con lotes de
/// `batch`: [`fixed_bytes`] más, por muestra, las activaciones guardadas para
/// el paso hacia atrás y sus gradientes (3 × la memoria de inferencia).
///
/// Cota **no medida todavía** (se mide en CI).
pub fn train_bytes(params: u64, scratch: u64, batch: usize) -> u64 {
    fixed_bytes(params) + 3 * batch as u64 * scratch
}

/// Lote más grande que cabe en `budget` bytes (0 si ni uno cabe).
pub fn max_batch(params: u64, scratch: u64, budget: u64) -> usize {
    let fixed = fixed_bytes(params);
    let per = 3 * scratch;
    if budget <= fixed || per == 0 {
        return 0;
    }
    ((budget - fixed) / per) as usize
}

pub(crate) fn order(n: usize, seed: u64, epoch: u64) -> Vec<usize> {
    let mut v: Vec<usize> = (0..n).collect();
    let mut h = mix(seed ^ mix(epoch ^ 0x0BAD_5EED));
    for i in (1..n).rev() {
        h = mix(h);
        let j = (h % (i as u64 + 1)) as usize;
        v.swap(i, j);
    }
    v
}

/// Evalúa `model` sobre `data` (sin aumentos).
pub fn evaluate(model: &dyn Segmenter, data: &dyn Samples, cancel: &CancelToken) -> Result<Confusion> {
    let k = model.classes();
    let mut c = Confusion::new(k);
    for i in 0..data.len() {
        cancel.check()?;
        let s = data.get(i, 0, false)?;
        let p = model.predict(s.image.view())?;
        let (_, h, w) = p.dim();
        let pred = (0..h * w).map(|q| {
            let (r, cc) = (q / w, q % w);
            let mut best = 0;
            for j in 1..k {
                if p[[j, r, cc]] > p[[best, r, cc]] {
                    best = j;
                }
            }
            best as u8
        });
        c.add(s.mask.iter().copied(), pred);
    }
    Ok(c)
}

/// Entrena `model` (nuevo o con pesos cargados, en un dispositivo con
/// autodiff) y devuelve la red lista para inferir ([`Trained`]).
///
/// `budget` es el presupuesto del motor: se reserva [`train_bytes`] durante
/// todo el entrenamiento. `on_epoch` recibe el informe y el modelo de cada
/// época (para guardar puntos de control o cortar antes); si devuelve error,
/// se detiene.
pub fn train<N: SegNet>(
    model: SegModel<N>,
    data: &dyn Samples,
    val: Option<&dyn Samples>,
    opts: &TrainOptions,
    budget: &Arc<MemoryBudget>,
    cancel: &CancelToken,
    mut on_epoch: impl FnMut(&EpochReport, &SegModel<N>) -> Result<()>,
) -> Result<Trained<N>> {
    let (k, b, tile) = (model.classes(), model.bands(), opts.tile);
    if opts.batch == 0 || opts.epochs == 0 || data.is_empty() {
        return Err(FloRastError::InvalidInput(
            "se necesitan lote ≥ 1, épocas ≥ 1 y al menos una muestra".into(),
        ));
    }
    if !model.device().is_autodiff() {
        return Err(FloRastError::InvalidInput(
            "el modelo debe estar en un dispositivo con autodiff (SegModel::on_device)".into(),
        ));
    }
    if tile == 0 || !tile.is_multiple_of(model.multiple()) {
        return Err(FloRastError::InvalidInput(format!(
            "tesela de {tile}: debe ser múltiplo de {}",
            model.multiple()
        )));
    }
    let weights = match &opts.class_weights {
        Some(w) if w.len() == k && w.iter().all(|v| v.is_finite() && *v >= 0.0) => w.clone(),
        Some(w) => {
            return Err(FloRastError::InvalidInput(format!(
                "{} pesos de clase para {k} clases (deben ser ≥ 0)",
                w.len()
            )));
        }
        None => vec![1.0; k],
    };
    let (params, scratch) = (model.num_params() as u64, model.scratch_bytes(tile));
    let need = train_bytes(params, scratch, opts.batch);
    budget.check_fits(need, "el entrenamiento")?;
    let _memory: Reservation =
        budget
            .try_reserve(need)
            .ok_or_else(|| FloRastError::OutOfMemory {
                needed: need,
                context: format!(
                    "el entrenamiento con lotes de {} (cabe un lote de hasta {})",
                    opts.batch,
                    max_batch(params, scratch, budget.limit().saturating_sub(budget.used()))
                ),
            })?;

    let device = model.device().clone();
    let mut model = model;
    let mut optim = AdamConfig::new().init();
    let mut reports = Vec::with_capacity(opts.epochs);
    let mut best: Option<(f64, usize, SegModel<N>)> = None;
    for epoch in 1..=opts.epochs {
        let t0 = Instant::now();
        let lr = if opts.cosine && opts.epochs > 1 {
            let t = (epoch - 1) as f64 / (opts.epochs - 1) as f64;
            let min = opts.lr / 100.0;
            min + 0.5 * (opts.lr - min) * (1.0 + (std::f64::consts::PI * t).cos())
        } else {
            opts.lr
        };
        let idx = order(data.len(), opts.seed, epoch as u64);
        let (mut loss_sum, mut batches) = (0f64, 0usize);
        for chunk in idx.chunks(opts.batch) {
            cancel.check()?;
            let samples = chunk
                .iter()
                .map(|&i| data.get(i, epoch as u64, opts.augment))
                .collect::<Result<Vec<_>>>()?;
            let (x, y, valid) = batch_tensors(&samples, b, k, tile, &weights, &device)?;
            if valid == 0.0 {
                continue;
            }
            let logits = model.logits(x);
            let loss = (log_softmax(logits, 1) * y).sum().neg().div_scalar(valid);
            let value = loss
                .clone()
                .into_data()
                .try_into_vec::<f32>()
                .map_err(|e| FloRastError::internal(format!("pérdida: {e:?}")))?
                .first()
                .copied()
                .unwrap_or(f32::NAN);
            if !value.is_finite() {
                return Err(FloRastError::internal(format!(
                    "la pérdida dejó de ser finita en la época {epoch}: baje la tasa de aprendizaje"
                )));
            }
            let grads = GradientsParams::from_grads(loss.backward(), model.net());
            let net = optim.step(lr, model.net().clone(), grads);
            model.set_net(net);
            loss_sum += f64::from(value);
            batches += 1;
        }
        let mut current = None;
        let (val_m, miou, acc) = match val {
            Some(v) if !v.is_empty() => {
                let inf = model.to_inference();
                let c = evaluate(&inf, v, cancel)?;
                current = Some(inf);
                (
                    Some((0..k).map(|j| c.class(j)).collect()),
                    c.mean_iou(),
                    c.accuracy(),
                )
            }
            _ => (None, None, None),
        };
        let r = EpochReport {
            epoch,
            train_loss: if batches > 0 {
                loss_sum / batches as f64
            } else {
                f64::NAN
            },
            val: val_m,
            val_mean_iou: miou,
            val_accuracy: acc,
            seconds: t0.elapsed().as_secs_f64(),
        };
        on_epoch(&r, &model)?;
        if opts.keep_best
            && let (Some(score), Some(inf)) = (miou, current)
            && best.as_ref().is_none_or(|(s, _, _)| score > *s)
        {
            best = Some((score, epoch, inf));
        }
        reports.push(r);
    }
    let (model, epoch) = match best {
        Some((_, e, m)) => (m, e),
        None => (model.to_inference(), opts.epochs),
    };
    Ok(Trained {
        model,
        reports,
        epoch,
    })
}

/// Tensores de un lote: imágenes `[n, b, T, T]`, objetivo one-hot ponderado
/// `[n, k, T, T]` (ceros donde se ignora) y el peso total (normalizador).
fn batch_tensors(
    samples: &[Sample],
    b: usize,
    k: usize,
    tile: usize,
    weights: &[f32],
    device: &Device,
) -> Result<(Tensor<4>, Tensor<4>, f32)> {
    let n = samples.len();
    let px = tile * tile;
    let mut x = Vec::with_capacity(n * b * px);
    let mut y = vec![0f32; n * k * px];
    let mut valid = 0f32;
    for (s_i, s) in samples.iter().enumerate() {
        if s.image.dim() != (b, tile, tile) || s.mask.dim() != (tile, tile) {
            return Err(FloRastError::InvalidInput(format!(
                "muestra de {:?} / {:?}; se esperaba {b}×{tile}×{tile}",
                s.image.dim(),
                s.mask.dim()
            )));
        }
        x.extend(s.image.iter().map(|v| if v.is_finite() { *v } else { 0.0 }));
        for (q, &m) in s.mask.iter().enumerate() {
            let m = usize::from(m);
            if m < k {
                let w = weights.get(m).copied().unwrap_or(1.0);
                if let Some(d) = y.get_mut((s_i * k + m) * px + q) {
                    *d = w;
                }
                valid += w;
            }
        }
    }
    let xt = Tensor::<4>::from_data(TensorData::new(x, [n, b, tile, tile]), device);
    let yt = Tensor::<4>::from_data(TensorData::new(y, [n, k, tile, tile]), device);
    Ok((xt, yt, valid))
}

/// Muestras leídas de rásteres reales con etiquetas GeoJSON: cada chip del
/// plan se lee con [`read_chip`] dentro de un presupuesto propio y se
/// normaliza; la máscara sale de [`Labels::mask`] (0 = fondo, `1..` las
/// clases del GeoJSON) y los píxeles sin dato quedan `IGNORE`.
pub struct ChipSamples {
    items: Vec<(usize, ChipRef)>,
    sources: Vec<(Arc<dyn BlockSource>, Labels)>,
    mean: Vec<f32>,
    std: Vec<f32>,
    seed: u64,
    rt: tokio::runtime::Handle,
    budget: Arc<MemoryBudget>,
    cache: Arc<TileCache>,
    compute: ComputePool,
}

impl ChipSamples {
    /// `sources[i]` = (ráster, etiquetas); `items` = (índice de fuente, chip).
    pub fn new(
        sources: Vec<(Arc<dyn BlockSource>, Labels)>,
        items: Vec<(usize, ChipRef)>,
        mean: Vec<f32>,
        std: Vec<f32>,
        seed: u64,
        rt: tokio::runtime::Handle,
        budget: Arc<MemoryBudget>,
    ) -> Result<Self> {
        if items.iter().any(|(s, _)| *s >= sources.len()) {
            return Err(FloRastError::InvalidInput(
                "chip de una fuente inexistente".into(),
            ));
        }
        if items.iter().any(|(_, c)| c.window.width != c.window.height) {
            return Err(FloRastError::InvalidInput(
                "los chips deben ser cuadrados".into(),
            ));
        }
        let cache = TileCache::new(&budget, 0);
        Ok(Self {
            items,
            sources,
            mean,
            std,
            seed,
            rt,
            budget,
            cache,
            compute: ComputePool::inline(),
        })
    }
}

impl Samples for ChipSamples {
    fn len(&self) -> usize {
        self.items.len()
    }

    fn get(&self, i: usize, epoch: u64, augment: bool) -> Result<Sample> {
        let (si, chip) = self
            .items
            .get(i)
            .ok_or_else(|| FloRastError::internal("muestra fuera de rango"))?;
        let (src, labels) = self
            .sources
            .get(*si)
            .ok_or_else(|| FloRastError::internal("fuente fuera de rango"))?;
        let ctx = SourceCtx {
            cache: &self.cache,
            compute: &self.compute,
            budget: &self.budget,
        };
        let cancel = CancelToken::new();
        let c = self
            .rt
            .block_on(read_chip(src.as_ref(), chip.window, &ctx, &cancel))?;
        let (b, h, w) = c.image.dim();
        if self.mean.len() != b || self.std.len() != b {
            return Err(FloRastError::InvalidInput(format!(
                "normalización para {} bandas y el ráster tiene {b}",
                self.mean.len()
            )));
        }
        let mut mask = labels.mask(chip.window);
        let mut image = Array3::<f32>::zeros((b, h, w));
        for ((k, r, cc), v) in c.image.indexed_iter() {
            image[[k, r, cc]] = if v.is_nan() {
                0.0
            } else {
                (v - self.mean[k]) / self.std[k]
            };
        }
        for r in 0..h {
            for cc in 0..w {
                if (0..b).all(|k| c.image[[k, r, cc]].is_nan()) {
                    mask[[r, cc]] = IGNORE;
                }
            }
        }
        if augment {
            let d = D4::sample(self.seed, epoch, chip.index as u64 ^ ((*si as u64) << 40));
            image = d.apply3(image.view())?;
            mask = d.apply2(mask.view())?;
        }
        Ok(Sample { image, mask })
    }
}

/// Guarda `model` en `path` con sus metadatos (atajo para los puntos de
/// control de `on_epoch`).
pub fn checkpoint<N: SegNet>(model: &SegModel<N>, path: &Path, info: &crate::ModelInfo) -> Result<()> {
    model.save_safetensors(path, info)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::unet::UNetModel;

    #[test]
    fn param_count_matches_burn() {
        let cfg = UNetConfig {
            in_channels: 3,
            classes: 2,
            base: 4,
            depth: 2,
        };
        let m = UNetModel::new(cfg).unwrap();
        // burn no cuenta como parámetros la media y la varianza de BatchNorm
        // (son estado): 2 BatchNorm × 2 estadísticas × canales, por bloque.
        let stats: u64 = 2 * 2 * (4 + 8 + 16) + 2 * 2 * (4 + 8);
        let ours = num_params(&cfg);
        let burn = m.num_params() as u64;
        assert!(
            burn == ours - stats || burn == ours,
            "burn {burn}, FloRast {ours}"
        );
    }

    #[test]
    fn shuffles_are_permutations_and_deterministic() {
        let a = order(50, 1, 3);
        let mut s = a.clone();
        s.sort();
        assert_eq!(s, (0..50).collect::<Vec<_>>());
        assert_eq!(a, order(50, 1, 3));
        assert_ne!(a, order(50, 1, 4));
    }

    struct Toy;
    impl Samples for Toy {
        fn len(&self) -> usize {
            8
        }
        // Clase 1 donde la banda 0 es positiva: un modelo debe aprenderlo.
        fn get(&self, i: usize, _: u64, _: bool) -> Result<Sample> {
            let image = Array3::from_shape_fn((1, 8, 8), |(_, r, c)| {
                if (r + c + i).is_multiple_of(3) {
                    1.0
                } else {
                    -1.0
                }
            });
            let mask = Array2::from_shape_fn((8, 8), |(r, c)| u8::from(image[[0, r, c]] > 0.0));
            Ok(Sample { image, mask })
        }
    }

    #[test]
    fn learns_a_trivial_rule_and_respects_budget() {
        let cfg = UNetConfig {
            in_channels: 1,
            classes: 2,
            base: 4,
            depth: 1,
        };
        let model = UNetModel::seeded(cfg, Device::flex().autodiff(), 0).unwrap();
        let opts = TrainOptions {
            tile: 8,
            epochs: 30,
            batch: 4,
            lr: 0.02,
            seed: 0,
            class_weights: None,
            augment: false,
            cosine: true,
            keep_best: true,
        };
        let budget = MemoryBudget::new(64 << 20);
        let cancel = CancelToken::new();
        let t = train(
            model,
            &Toy,
            Some(&Toy as &dyn Samples),
            &opts,
            &budget,
            &cancel,
            |_, _| Ok(()),
        )
        .unwrap();
        let (m, rep) = (t.model, t.reports);
        assert_eq!(budget.used(), 0);
        let best = rep.iter().filter_map(|r| r.val_mean_iou).fold(0.0, f64::max);
        assert_eq!(rep[t.epoch - 1].val_mean_iou, Some(best));
        let last = rep.last().unwrap();
        assert!(last.train_loss < rep[0].train_loss);
        let chosen = &rep[t.epoch - 1];
        assert!(chosen.val_accuracy.unwrap() > 0.95, "{chosen:?}");
        assert!(evaluate(&m, &Toy, &cancel).unwrap().accuracy().unwrap() > 0.95);

        // Sin memoria suficiente: error claro antes de empezar.
        let tiny = MemoryBudget::new(1024);
        let model = UNetModel::seeded(cfg, Device::flex().autodiff(), 0).unwrap();
        let e = train(model, &Toy, None, &opts, &tiny, &cancel, |_, _| Ok(()));
        assert!(matches!(e, Err(FloRastError::OutOfMemory { .. })));
    }

    /// Todos los pesos de una red, en orden.
    fn weights(m: &UNetModel) -> Vec<f32> {
        struct All(Vec<f32>);
        impl burn::module::ModuleVisitor for All {
            fn visit_float<const D: usize>(&mut self, p: &burn::module::Param<Tensor<D>>) {
                self.0.extend(p.val().into_data().try_into_vec::<f32>().unwrap());
            }
        }
        let mut v = All(Vec::new());
        burn::module::Module::visit(m.net(), &mut v);
        v.0
    }

    /// Los pesos iniciales también salen de la semilla, aunque otro
    /// entrenamiento los esté sorteando al mismo tiempo.
    #[test]
    fn same_seed_same_training() {
        let run = |seed: u64| {
            let cfg = UNetConfig {
                in_channels: 1,
                classes: 2,
                base: 4,
                depth: 1,
            };
            let opts = TrainOptions {
                tile: 8,
                epochs: 3,
                batch: 4,
                lr: 0.02,
                seed,
                class_weights: None,
                augment: false,
                cosine: true,
                keep_best: true,
            };
            let model = UNetModel::seeded(cfg, Device::flex().autodiff(), seed).unwrap();
            let start = weights(&model);
            let budget = MemoryBudget::new(64 << 20);
            let t = train(
                model,
                &Toy,
                None,
                &opts,
                &budget,
                &CancelToken::new(),
                |_, _| Ok(()),
            )
            .unwrap();
            let losses: Vec<f64> = t.reports.iter().map(|r| r.train_loss).collect();
            (start, losses)
        };
        let want = run(1);
        assert_ne!(want.0, run(2).0);
        std::thread::scope(|s| {
            let runs = [1, 2, 1, 3].map(|k| (k, s.spawn(move || run(k))));
            for (k, r) in runs {
                let (start, losses) = r.join().unwrap();
                assert_eq!(start == want.0, k == 1, "pesos iniciales, semilla {k}");
                if k == 1 {
                    assert_eq!(losses, want.1);
                }
            }
        });
    }
}
