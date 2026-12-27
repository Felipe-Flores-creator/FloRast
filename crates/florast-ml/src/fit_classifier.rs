// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! De rásteres y etiquetas GeoJSON a un modelo clásico listo para usar:
//! abre los archivos, reparte los píxeles por bloques, toma la muestra,
//! entrena, guarda y mide.
//!
//! Las métricas se calculan sobre **todos** los píxeles etiquetados de
//! validación y prueba, no sobre una muestra balanceada.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use florast_core::{
    CancelToken, ComputePool, FloRastError, MemoryBudget, Result, SourceCtx, TileCache,
};
use futures::future::join_all;
use safetensors::tensor::{Dtype, SafeTensors, TensorView, serialize};

use crate::classify::PixelModel;
use crate::features::{Feature, FeatureSet};
use crate::forest::{Forest, ForestOptions, argmax};
use crate::images::{
    BACKGROUND, FitImage, check_images, check_output, invalid, open, pixel_metres,
};
use crate::metrics::{ClassMetrics, Confusion, IGNORE};
use crate::modelfile::{ClassicInfo, ModelInfo};
use crate::sampling::{
    PixelData, PixelImage, PixelSplit, SampleOptions, SampleSet, Unlabeled, sample_pixels,
};
use crate::split::{SpatialSplit, Split};
use crate::svm::{Kernel, Svm, SvmOptions};

/// Nombre de Random Forest en [`ModelInfo::arch`].
pub const RANDOM_FOREST: &str = "random_forest";
/// Nombre de la SVM en [`ModelInfo::arch`].
pub const SVM: &str = "svm";

/// Con menos píxeles que éstos, se avisa que la clase tiene pocas muestras.
const FEW: usize = 50;

/// Píxeles de validación por clase para ajustar las probabilidades de la SVM.
const CALIBRATION: usize = 1000;

/// Qué modelo entrenar.
#[derive(Debug, Clone)]
pub enum ClassicModel {
    /// Random Forest.
    Forest(ForestOptions),
    /// Máquina de vectores de soporte.
    Svm(SvmOptions),
}

/// Opciones de [`fit_classifier`].
#[derive(Debug, Clone)]
pub struct ClassifierOptions {
    /// Modelo y sus opciones.
    pub model: ClassicModel,
    /// Semilla de la división y de la muestra.
    pub seed: u64,
    /// Atributo del GeoJSON con la clase; `None` = una sola, `"objeto"`.
    pub class_property: Option<String>,
    /// Qué es lo que ningún polígono cubre.
    pub unlabeled: Unlabeled,
    /// Variables además de las bandas (bandas contadas desde 0).
    pub extra: Vec<Feature>,
    /// Radios de las texturas (píxeles).
    pub radii: Vec<usize>,
    /// Máximo de píxeles de entrenamiento por clase.
    pub samples_per_class: usize,
    /// Lado de los bloques de la división espacial (píxeles); `None` = un
    /// décimo de la imagen más chica, entre 16 y 512.
    pub block: Option<usize>,
    /// Fracción de bloques para validación.
    pub val_fraction: f64,
    /// Fracción de bloques para prueba.
    pub test_fraction: f64,
}

/// Recursos del motor para entrenar.
#[derive(Clone, Copy)]
pub struct FitResources<'a> {
    /// Runtime de E/S. No se debe llamar desde uno de sus hilos.
    pub io: &'a tokio::runtime::Handle,
    /// Pool de cómputo.
    pub compute: &'a ComputePool,
    /// Hilos del pool.
    pub threads: usize,
    /// Presupuesto de memoria.
    pub budget: &'a Arc<MemoryBudget>,
    /// Cancelación.
    pub cancel: &'a CancelToken,
}

/// Resultado de [`fit_classifier`].
#[derive(Debug, Clone)]
pub struct ClassifierReport {
    /// Metadatos del modelo guardado.
    pub info: ModelInfo,
    /// Píxeles de entrenamiento usados de cada clase.
    pub samples: Vec<usize>,
    /// Píxeles de entrenamiento etiquetados que había de cada clase.
    pub available: Vec<u64>,
    /// Lado de los bloques, si la división se sorteó.
    pub block: Option<usize>,
    /// Importancia de cada variable, de mayor a menor (suma 1). Vacía en la
    /// SVM, que no la da.
    pub importance: Vec<(String, f64)>,
    /// Métricas por clase en validación, si hay.
    pub val: Option<Vec<ClassMetrics>>,
    /// Métricas por clase en prueba, si hay.
    pub test: Option<Vec<ClassMetrics>>,
    /// Avisos para quien entrena.
    pub warnings: Vec<String>,
}

fn bytes<T: Copy, const N: usize>(v: &[T], f: fn(T) -> [u8; N]) -> Vec<u8> {
    v.iter().flat_map(|x| f(*x)).collect()
}

type Tensor = (&'static str, Dtype, Vec<usize>, Vec<u8>);

fn floats(name: &'static str, shape: Vec<usize>, v: &[f32]) -> Tensor {
    (name, Dtype::F32, shape, bytes(v, f32::to_le_bytes))
}

fn write(tensors: &[Tensor], info: &ModelInfo, path: &Path) -> Result<()> {
    let fail = |e: &dyn std::fmt::Display| {
        FloRastError::internal(format!("guardar el modelo '{}': {e}", path.display()))
    };
    let views = tensors
        .iter()
        .map(|(k, t, s, d)| Ok((*k, TensorView::new(*t, s.clone(), d).map_err(|e| fail(&e))?)))
        .collect::<Result<Vec<_>>>()?;
    let meta = serde_json::to_string(info).map_err(|e| fail(&e))?;
    let data = serialize(views, Some(HashMap::from([("florast".to_string(), meta)])))
        .map_err(|e| fail(&e))?;
    // A un temporal y luego se renombra: un corte no deja un modelo roto.
    let tmp = path.with_extension("safetensors.tmp");
    std::fs::write(&tmp, data)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            FloRastError::io(path, e)
        })
}

/// Guarda `forest` en `path` (`.safetensors`, con los metadatos `info`).
pub fn save_forest(forest: &Forest, info: &ModelInfo, path: &Path) -> Result<()> {
    let u = |k, v: &[u32]| (k, Dtype::U32, vec![v.len()], bytes(v, u32::to_le_bytes));
    let leaves = forest.probs.len() / forest.classes;
    let tensors = [
        u("roots", &forest.roots),
        u("feature", &forest.feature),
        floats("threshold", vec![forest.nodes()], &forest.threshold),
        u("left", &forest.left),
        u("right", &forest.right),
        floats("probs", vec![leaves, forest.classes], &forest.probs),
    ];
    write(&tensors, info, path)
}

/// Guarda `svm` en `path`. El kernel y la escala de las probabilidades van en
/// `info`, que debe venir de [`fit_classifier`].
pub fn save_svm(svm: &Svm, info: &ModelInfo, path: &Path) -> Result<()> {
    let (p, k) = (svm.features(), svm.classes());
    let mut tensors = vec![
        floats("mean", vec![p], &svm.mean),
        floats("std", vec![p], &svm.std),
        floats("bias", vec![k], &svm.bias),
        floats("coef", vec![svm.coef.len() / k, k], &svm.coef),
    ];
    if svm.kernel != Kernel::Linear {
        tensors.push(floats("vectors", vec![svm.support(), p], &svm.vectors));
    }
    write(&tensors, info, path)
}

fn bad_model(path: &Path, m: impl std::fmt::Display) -> FloRastError {
    FloRastError::InvalidInput(format!("modelo '{}': {m}", path.display()))
}

fn words(file: &SafeTensors<'_>, name: &str, dtype: Dtype, path: &Path) -> Result<Vec<[u8; 4]>> {
    let t = file.tensor(name).map_err(|e| bad_model(path, e))?;
    if t.dtype() != dtype {
        let m = format!("el tensor '{name}' es de otro tipo");
        return Err(bad_model(path, m));
    }
    Ok(t.data().as_chunks::<4>().0.to_vec())
}

/// Carga un bosque y lo revisa entero: un archivo dañado da un error.
pub fn load_forest(info: &ModelInfo, path: &Path) -> Result<Forest> {
    let classic = info.classic.as_ref();
    let classic = classic.ok_or_else(|| bad_model(path, "no describe sus variables"))?;
    let data = std::fs::read(path).map_err(|e| FloRastError::io(path, e))?;
    let file = SafeTensors::deserialize(&data).map_err(|e| bad_model(path, e))?;
    let u = |name: &str| -> Result<Vec<u32>> {
        let w = words(&file, name, Dtype::U32, path)?;
        Ok(w.into_iter().map(u32::from_le_bytes).collect())
    };
    let f = |name: &str| -> Result<Vec<f32>> {
        let w = words(&file, name, Dtype::F32, path)?;
        Ok(w.into_iter().map(f32::from_le_bytes).collect())
    };
    let forest = Forest {
        features: classic.features.len(),
        classes: info.classes.len(),
        roots: u("roots")?,
        feature: u("feature")?,
        threshold: f("threshold")?,
        left: u("left")?,
        right: u("right")?,
        probs: f("probs")?,
    };
    forest.check().map_err(|m| bad_model(path, m))?;
    Ok(forest)
}

/// Carga una SVM y la revisa.
pub fn load_svm(info: &ModelInfo, path: &Path) -> Result<Svm> {
    let classic = info.classic.as_ref();
    let classic = classic.ok_or_else(|| bad_model(path, "no describe sus variables"))?;
    let number = |k: &str| classic.params.get(k).and_then(serde_json::Value::as_f64);
    let kernel = match classic.params.get("kernel").and_then(|v| v.as_str()) {
        Some("linear") => Kernel::Linear,
        Some("rbf") => Kernel::Rbf {
            gamma: number("gamma").ok_or_else(|| bad_model(path, "falta `gamma`"))?,
        },
        _ => return Err(bad_model(path, "kernel desconocido")),
    };
    let data = std::fs::read(path).map_err(|e| FloRastError::io(path, e))?;
    let file = SafeTensors::deserialize(&data).map_err(|e| bad_model(path, e))?;
    let f = |name: &str| -> Result<Vec<f32>> {
        let w = words(&file, name, Dtype::F32, path)?;
        Ok(w.into_iter().map(f32::from_le_bytes).collect())
    };
    let svm = Svm {
        kernel,
        mean: f("mean")?,
        std: f("std")?,
        bias: f("bias")?,
        vectors: match kernel {
            Kernel::Linear => Vec::new(),
            Kernel::Rbf { .. } => f("vectors")?,
        },
        coef: f("coef")?,
        scale: number("probability_scale"),
    };
    svm.check().map_err(|m| bad_model(path, m))?;
    if svm.features() != classic.features.len() || svm.classes() != info.classes.len() {
        return Err(bad_model(path, "sus tensores no calzan con su descripción"));
    }
    Ok(svm)
}

/// Carga el modelo clásico que diga `info`.
pub fn load_classic(info: &ModelInfo, path: &Path) -> Result<Arc<dyn PixelModel>> {
    Ok(match info.arch.as_str() {
        RANDOM_FOREST => Arc::new(load_forest(info, path)?),
        SVM => Arc::new(load_svm(info, path)?),
        a => return Err(bad_model(path, format!("'{a}' no es un modelo clásico"))),
    })
}

/// Mide `model` en todos los píxeles etiquetados de `split`; `None` si no hay.
async fn measure(
    data: &PixelData,
    model: &Arc<dyn PixelModel>,
    split: Split,
    ctx: &SourceCtx<'_>,
    r: &FitResources<'_>,
    progress: &dyn Fn(usize, usize),
) -> Result<Option<Vec<ClassMetrics>>> {
    let mut all = Confusion::new(data.classes());
    let windows = data.windows(split);
    for (done, &(image, w)) in windows.iter().enumerate() {
        r.cancel.check()?;
        progress(done, windows.len());
        let truth = data.classes_in(image, w)?;
        if truth.iter().all(|t| *t == IGNORE) {
            continue;
        }
        let (x, _memory) = data.read(image, w, ctx, r.cancel).await?;
        let (x, truth) = (Arc::new(x), Arc::new(truth));
        let step = w.height.div_ceil(r.threads.max(1)).max(1);
        let parts = (0..w.height).step_by(step).map(|from| {
            let (x, truth) = (Arc::clone(&x), Arc::clone(&truth));
            let (model, cancel) = (Arc::clone(model), r.cancel.clone());
            r.compute.run(move || {
                let mut c = Confusion::new(model.classes());
                let mut p = vec![0.0; model.classes()];
                let rows = x.outer_iter().zip(truth.outer_iter());
                for (row, truth) in rows.skip(from).take(step) {
                    cancel.check()?;
                    for (px, t) in row.outer_iter().zip(truth) {
                        if *t != IGNORE && px.iter().all(|v| !v.is_nan()) {
                            model.predict(px, &mut p);
                            c.add([*t], [argmax(&p) as u8]);
                        }
                    }
                }
                Ok(c)
            })
        });
        // Se espera a todas antes de mirar errores: ninguna queda corriendo.
        for c in join_all(parts).await {
            all.merge(&c?);
        }
    }
    progress(windows.len(), windows.len());
    Ok((all.total() > 0).then(|| (0..data.classes()).map(|k| all.class(k)).collect()))
}

/// Media y desviación de cada banda en la muestra. No se usan al aplicar el
/// modelo; quedan en los metadatos para saber con qué valores se entrenó.
fn band_stats(s: &SampleSet, bands: usize) -> (Vec<f32>, Vec<f32>) {
    (0..bands)
        .map(|b| {
            let v = s.x.column(b);
            let n = v.len().max(1) as f64;
            let mean = v.iter().map(|x| f64::from(*x)).sum::<f64>() / n;
            let var = v
                .iter()
                .map(|x| (f64::from(*x) - mean).powi(2))
                .sum::<f64>()
                / n;
            (mean as f32, var.sqrt() as f32)
        })
        .unzip()
}

/// Modelo recién entrenado (el bosque, con la importancia de sus variables).
enum Fitted {
    Forest(Forest, Vec<f64>),
    Svm(Svm),
}

impl Fitted {
    fn arch(&self) -> &'static str {
        match self {
            Self::Forest(..) => RANDOM_FOREST,
            Self::Svm(_) => SVM,
        }
    }

    fn bytes(&self) -> u64 {
        match self {
            Self::Forest(f, _) => f.bytes(),
            Self::Svm(s) => s.bytes(),
        }
    }

    fn params(&self, o: &ClassicModel) -> serde_json::Map<String, serde_json::Value> {
        let mut m = serde_json::Map::new();
        let mut put = |k: &str, v: serde_json::Value| {
            m.insert(k.into(), v);
        };
        match (self, o) {
            (Self::Forest(..), ClassicModel::Forest(o)) => {
                put("trees", o.trees.into());
                if let Some(d) = o.max_depth {
                    put("max_depth", d.into());
                }
                put("min_leaf", o.min_leaf.into());
            }
            (Self::Svm(s), ClassicModel::Svm(o)) => {
                put("c", o.c.into());
                match s.kernel {
                    Kernel::Linear => put("kernel", "linear".into()),
                    Kernel::Rbf { gamma } => {
                        put("kernel", "rbf".into());
                        put("gamma", gamma.into());
                        put("support_vectors", s.support().into());
                    }
                }
                if let Some(v) = s.scale {
                    put("probability_scale", v.into());
                }
            }
            _ => {}
        }
        m
    }
}

/// Entrena un clasificador de píxeles y lo guarda en `output`
/// (`.safetensors`, listo para [`crate::prepare_segment`]).
///
/// Bloquea hasta terminar. `progress(etapa, hechos, total)` avisa el avance
/// de cada etapa.
pub fn fit_classifier(
    images: &[FitImage],
    output: &Path,
    o: &ClassifierOptions,
    r: &FitResources<'_>,
    progress: &dyn Fn(&'static str, usize, usize),
) -> Result<ClassifierReport> {
    let given = check_images(images)?;
    check_output(output)?;
    progress("apertura de archivos", 0, 1);
    let property = o.class_property.as_deref();
    let (sources, names) = open(images, property, r.io, r.cancel)?;
    let bands = sources.first().map_or(0, |(s, _)| s.spec().bands);
    let features = FeatureSet::standard(bands, &o.extra, &o.radii)?;
    let seed = o.seed;
    let block = (given == 0).then(|| {
        o.block.unwrap_or_else(|| {
            let side = |s: &florast_core::RasterSpec| s.width.max(s.height);
            let small = sources.iter().map(|(s, _)| side(s.spec())).min();
            (small.unwrap_or(0) / 10).clamp(16.max(2 * features.radius() + 1), 512)
        })
    });
    let pixel_size = sources.first().and_then(|(s, _)| pixel_metres(s.as_ref()));
    let list = sources
        .into_iter()
        .zip(images)
        .enumerate()
        .map(|(i, ((source, labels), im))| {
            let split = match (im.split, block) {
                (Some(s), _) => PixelSplit::Whole(s),
                (None, b) => PixelSplit::Blocks(SpatialSplit::new(
                    b.unwrap_or(0),
                    (1.0 - o.val_fraction - o.test_fraction).max(0.0),
                    o.val_fraction,
                    // Que dos imágenes del mismo tamaño no repitan el sorteo.
                    seed.wrapping_add(i as u64),
                )?),
            };
            Ok(PixelImage {
                source,
                labels,
                split,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let data = PixelData::new(list, features, o.unlabeled)?;
    let mut classes = Vec::with_capacity(names.len() + 1);
    if o.unlabeled == Unlabeled::Background {
        classes.push(BACKGROUND.to_string());
    }
    classes.extend(names);

    let cache = TileCache::new(r.budget, 0);
    let ctx = SourceCtx {
        cache: &cache,
        compute: r.compute,
        budget: r.budget,
    };
    let sample = r.io.block_on(sample_pixels(
        &data,
        &SampleOptions {
            split: Split::Train,
            per_class: o.samples_per_class,
            seed,
        },
        &ctx,
        r.cancel,
        &|d, t| progress("muestra", d, t),
    ))?;
    let without: Vec<&str> = classes
        .iter()
        .zip(&sample.counts)
        .filter(|(_, n)| **n == 0)
        .map(|(k, _)| k.as_str())
        .collect();
    if !without.is_empty() {
        return Err(invalid(format!(
            "sin píxeles de entrenamiento para: {}. Etiquete más zonas de esas clases, use un \
             `block` menor u otra semilla, o indique la división de cada imagen",
            without.join(", ")
        )));
    }
    let mut warnings: Vec<String> = classes
        .iter()
        .zip(&sample.counts)
        .filter(|(_, n)| **n < FEW)
        .map(|(k, n)| format!("la clase '{k}' tiene solo {n} píxeles de entrenamiento"))
        .collect();

    let (mean, std) = band_stats(&sample, bands);
    let (samples, available) = (sample.counts.clone(), sample.available.clone());
    let fitted = match &o.model {
        ClassicModel::Forest(f) => {
            let (forest, importance) = r.io.block_on(Forest::train(
                &Arc::new(sample),
                classes.len(),
                f,
                r.compute,
                r.threads,
                r.budget,
                r.cancel,
                &|d, t| progress("entrenamiento", d, t),
            ))?;
            Fitted::Forest(forest, importance)
        }
        ClassicModel::Svm(s) => {
            let (mut svm, slow) = r.io.block_on(Svm::train(
                &sample,
                classes.len(),
                s,
                r.compute,
                r.threads,
                r.budget,
                r.cancel,
                &|d, t| progress("entrenamiento", d, t),
            ))?;
            drop(sample);
            for k in slow.iter().filter_map(|k| classes.get(*k)) {
                warnings.push(format!(
                    "la clase '{k}' no terminó de ajustarse: pruebe con un `c` menor"
                ));
            }
            let val = r.io.block_on(sample_pixels(
                &data,
                &SampleOptions {
                    split: Split::Val,
                    per_class: CALIBRATION,
                    seed,
                },
                &ctx,
                r.cancel,
                &|d, t| progress("probabilidades", d, t),
            ))?;
            svm.calibrate(&val, r.cancel)?;
            if !svm.has_probabilities() {
                warnings.push(
                    "sin píxeles de validación: el modelo da clases, pero no probabilidades".into(),
                );
            }
            Fitted::Svm(svm)
        }
    };
    let size = 3 * fitted.bytes();
    // El modelo, y sus copias al escribir el archivo.
    let _memory = r
        .budget
        .try_reserve(size)
        .ok_or_else(|| FloRastError::OutOfMemory {
            needed: size,
            context: "guardar el modelo: use menos árboles, un `min_leaf` mayor o menos muestras"
                .into(),
        })?;
    let mut params = fitted.params(&o.model);
    params.insert("samples_per_class".into(), o.samples_per_class.into());
    let info = ModelInfo {
        arch: fitted.arch().into(),
        version: 1,
        in_channels: bands,
        classes,
        base: 0,
        depth: 0,
        resnet: None,
        mean,
        std,
        pixel_size,
        tile: None,
        min_size: None,
        classic: Some(ClassicInfo {
            features: data.features().clone(),
            params,
        }),
    };
    let (model, importance): (Arc<dyn PixelModel>, _) = match fitted {
        Fitted::Forest(f, importance) => {
            save_forest(&f, &info, output)?;
            (Arc::new(f), importance)
        }
        Fitted::Svm(s) => {
            save_svm(&s, &info, output)?;
            (Arc::new(s), Vec::new())
        }
    };
    let names = data.features().list().iter().map(Feature::name);
    let mut order: Vec<(String, f64)> = names.zip(importance).collect();
    order.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut check = |split, stage: &'static str, name: &str, wanted: bool| {
        let m =
            r.io.block_on(measure(&data, &model, split, &ctx, r, &|d, t| {
                progress(stage, d, t);
            }))?;
        match &m {
            None if wanted => warnings.push(format!("no quedó ningún píxel de {name}")),
            None => {}
            Some(m) => {
                for (k, _) in info.classes.iter().zip(m).filter(|(_, m)| m.support == 0) {
                    warnings.push(format!("la clase '{k}' no quedó en {name}: no se midió"));
                }
            }
        }
        Ok::<_, FloRastError>(m)
    };
    let auto = given == 0;
    let val = check(
        Split::Val,
        "validación",
        "validación",
        auto && o.val_fraction > 0.0,
    )?;
    let test = check(
        Split::Test,
        "prueba",
        "prueba",
        auto && o.test_fraction > 0.0,
    )?;
    Ok(ClassifierReport {
        info,
        samples,
        available,
        block,
        importance: order,
        val,
        test,
        warnings,
    })
}
