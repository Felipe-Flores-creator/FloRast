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

/// Nombre de Random Forest en [`ModelInfo::arch`].
pub const RANDOM_FOREST: &str = "random_forest";

/// Con menos píxeles que éstos, se avisa que la clase tiene pocas muestras.
const FEW: usize = 50;

/// Opciones de [`fit_classifier`].
#[derive(Debug, Clone)]
pub struct ClassifierOptions {
    /// Opciones del bosque. Su semilla sirve también para la división y la
    /// muestra.
    pub forest: ForestOptions,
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
    /// Importancia de cada variable, de mayor a menor (suma 1).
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

/// Guarda `forest` en `path` (`.safetensors`, con los metadatos `info`).
pub fn save_forest(forest: &Forest, info: &ModelInfo, path: &Path) -> Result<()> {
    let fail = |e: &dyn std::fmt::Display| {
        FloRastError::internal(format!("guardar el modelo '{}': {e}", path.display()))
    };
    let u = |v: &[u32]| bytes(v, u32::to_le_bytes);
    let f = |v: &[f32]| bytes(v, f32::to_le_bytes);
    let n = forest.nodes();
    let leaves = forest.probs.len() / forest.classes;
    let tensors = [
        ("roots", Dtype::U32, vec![forest.trees()], u(&forest.roots)),
        ("feature", Dtype::U32, vec![n], u(&forest.feature)),
        ("threshold", Dtype::F32, vec![n], f(&forest.threshold)),
        ("left", Dtype::U32, vec![n], u(&forest.left)),
        ("right", Dtype::U32, vec![n], u(&forest.right)),
        (
            "probs",
            Dtype::F32,
            vec![leaves, forest.classes],
            f(&forest.probs),
        ),
    ];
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

/// Carga un bosque y lo revisa entero: un archivo dañado da un error.
pub fn load_forest(info: &ModelInfo, path: &Path) -> Result<Forest> {
    let bad = |m: String| FloRastError::InvalidInput(format!("modelo '{}': {m}", path.display()));
    let classic = info
        .classic
        .as_ref()
        .ok_or_else(|| bad("no describe sus variables".into()))?;
    let data = std::fs::read(path).map_err(|e| FloRastError::io(path, e))?;
    let file = SafeTensors::deserialize(&data).map_err(|e| bad(e.to_string()))?;
    let words = |name: &str, dtype: Dtype| -> Result<Vec<[u8; 4]>> {
        let t = file.tensor(name).map_err(|e| bad(e.to_string()))?;
        if t.dtype() != dtype {
            return Err(bad(format!("el tensor '{name}' es de otro tipo")));
        }
        Ok(t.data().as_chunks::<4>().0.to_vec())
    };
    let u = |name: &str| -> Result<Vec<u32>> {
        Ok(words(name, Dtype::U32)?
            .into_iter()
            .map(u32::from_le_bytes)
            .collect())
    };
    let f = |name: &str| -> Result<Vec<f32>> {
        Ok(words(name, Dtype::F32)?
            .into_iter()
            .map(f32::from_le_bytes)
            .collect())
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
    forest.check().map_err(bad)?;
    Ok(forest)
}

/// Mide `model` en todos los píxeles etiquetados de `split`; `None` si no hay.
async fn measure<M: PixelModel + 'static>(
    data: &PixelData,
    model: &Arc<M>,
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
/// bosque; quedan en los metadatos para saber con qué valores se entrenó.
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
    let seed = o.forest.seed;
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
    let sample = Arc::new(sample);
    let (forest, importance) = r.io.block_on(Forest::train(
        &sample,
        classes.len(),
        &o.forest,
        r.compute,
        r.threads,
        r.budget,
        r.cancel,
        &|d, t| progress("entrenamiento", d, t),
    ))?;
    drop(sample);
    let _memory = r
        .budget
        // El bosque, y sus copias al escribir el archivo.
        .try_reserve(3 * forest.bytes())
        .ok_or_else(|| FloRastError::OutOfMemory {
            needed: 3 * forest.bytes(),
            context: "guardar el bosque: use menos árboles o un `min_leaf` mayor".into(),
        })?;
    let info = ModelInfo {
        arch: RANDOM_FOREST.into(),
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
            params: [
                ("trees", Some(o.forest.trees)),
                ("max_depth", o.forest.max_depth),
                ("min_leaf", Some(o.forest.min_leaf)),
                ("samples_per_class", Some(o.samples_per_class)),
            ]
            .into_iter()
            .filter_map(|(k, v)| Some((k.to_string(), v?.into())))
            .collect(),
        }),
    };
    save_forest(&forest, &info, output)?;

    let mut order: Vec<(String, f64)> = data
        .features()
        .list()
        .iter()
        .map(Feature::name)
        .zip(importance)
        .collect();
    order.sort_by(|a, b| b.1.total_cmp(&a.1));
    let forest = Arc::new(forest);
    let mut check = |split, stage: &'static str, name: &str, wanted: bool| {
        let m =
            r.io.block_on(measure(&data, &forest, split, &ctx, r, &|d, t| {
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
