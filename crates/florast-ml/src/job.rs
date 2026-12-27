// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Segmentar un ráster completo a un COG: abrir la entrada, cargar el
//! modelo (sus metadatos dicen bandas, normalización y clases), y escribir
//! la salida por bloques con el motor.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use florast_core::{BlockSource, FloRastError, MapJob, Prepare, Reservation, Result};
use florast_io::{CogOptions, CogSource, CogWriter, StoreOptions};
#[cfg(feature = "nn")]
use ndarray::{Array3, ArrayView3};

use crate::classify::PixelClassification;
use crate::fit_classifier::{RANDOM_FOREST, SVM, load_classic};
use crate::modelfile::ModelInfo;
#[cfg(feature = "nn")]
use crate::resunet::{ResUNetConfig, ResUNetModel};
use crate::segment::SegmentOutput;
#[cfg(feature = "nn")]
use crate::segment::{SegmentOptions, Segmentation, Segmenter};
#[cfg(feature = "nn")]
use crate::unet::{UNetConfig, UNetModel};

/// Pedido de segmentación.
#[derive(Debug, Clone)]
pub struct SegmentRequest {
    /// Ráster de entrada (ruta local o URL de un COG).
    pub input: String,
    /// Modelo (`.safetensors` con metadatos FloRast).
    pub model: PathBuf,
    /// COG de salida.
    pub output: PathBuf,
    /// Lado de la tesela; por defecto el del modelo o 256. Un modelo que
    /// clasifica píxeles no usa teselas: indicarla es un error.
    pub tile: Option<usize>,
    /// Solape; por defecto 1/8 de la tesela. Igual que `tile`.
    pub overlap: Option<usize>,
    /// `true` = una banda de probabilidad por clase; `false` = la clase.
    pub probabilities: bool,
    /// Opciones del COG.
    pub cog: CogOptions,
}

/// Modelo con su memoria reservada mientras dure el trabajo.
#[cfg(feature = "nn")]
struct Reserved {
    model: Box<dyn Segmenter>,
    _memory: Reservation,
}

#[cfg(feature = "nn")]
impl Segmenter for Reserved {
    fn bands(&self) -> usize {
        self.model.bands()
    }
    fn classes(&self) -> usize {
        self.model.classes()
    }
    fn multiple(&self) -> usize {
        self.model.multiple()
    }
    fn scratch_bytes(&self, tile: usize) -> u64 {
        self.model.scratch_bytes(tile)
    }
    fn predict(&self, input: ArrayView3<'_, f32>) -> Result<Array3<f32>> {
        self.model.predict(input)
    }
}

fn same_file(a: &Path, b: &str) -> bool {
    match (a.canonicalize(), Path::new(b).canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Carga el modelo de `path` según la arquitectura de sus metadatos.
#[cfg(feature = "nn")]
pub fn load_model(info: &ModelInfo, path: &Path) -> Result<Box<dyn Segmenter>> {
    let classes = info.classes.len();
    Ok(match (info.arch.as_str(), info.resnet) {
        ("resunet", Some(resnet)) => Box::new(ResUNetModel::load_safetensors(
            ResUNetConfig {
                in_channels: info.in_channels,
                classes,
                resnet,
            },
            path,
        )?),
        ("unet", _) => Box::new(UNetModel::load_safetensors(
            UNetConfig {
                in_channels: info.in_channels,
                classes,
                base: info.base,
                depth: info.depth,
            },
            path,
        )?),
        (a, _) => {
            return Err(FloRastError::InvalidInput(format!(
                "arquitectura '{a}' no soportada"
            )));
        }
    })
}

fn open(req: &SegmentRequest, p: &mut Prepare<'_>) -> Result<Arc<CogSource>> {
    p.stage("apertura de archivos");
    let url = req.input.clone();
    p.block_on(async move { CogSource::open(&url, &StoreOptions::default()).await })
        .map(Arc::new)
}

/// Clasificación píxel a píxel (modelos clásicos).
fn pixels(
    req: &SegmentRequest,
    info: &ModelInfo,
    output: SegmentOutput,
    memory: Reservation,
    p: &mut Prepare<'_>,
) -> Result<Arc<dyn BlockSource>> {
    if req.tile.is_some() || req.overlap.is_some() {
        return Err(FloRastError::InvalidInput(format!(
            "`tile` y `overlap` no se usan con un modelo '{}': clasifica cada píxel por separado",
            info.arch
        )));
    }
    let model = load_classic(info, &req.model)?;
    let features = info
        .classic
        .as_ref()
        .map(|c| c.features.clone())
        .ok_or_else(|| FloRastError::internal("modelo clásico sin variables"))?;
    let src = open(req, p)?;
    Ok(Arc::new(PixelClassification::new(
        src,
        model,
        features,
        output,
        Some(memory),
    )?))
}

/// Segmentación por teselas (redes neuronales).
#[cfg(feature = "nn")]
fn tiles(
    req: &SegmentRequest,
    info: &ModelInfo,
    output: SegmentOutput,
    memory: Reservation,
    p: &mut Prepare<'_>,
) -> Result<Arc<dyn BlockSource>> {
    let model = load_model(info, &req.model)?;
    let src = open(req, p)?;
    let tile = req.tile.or(info.tile).unwrap_or(256);
    let overlap = req.overlap.unwrap_or((tile / 8) & !1);
    Ok(Arc::new(Segmentation::new(
        src,
        Arc::new(Reserved {
            model,
            _memory: memory,
        }),
        SegmentOptions {
            tile,
            overlap,
            mean: info.mean.clone(),
            std: info.std.clone(),
            output,
        },
    )?))
}

#[cfg(not(feature = "nn"))]
fn tiles(
    _: &SegmentRequest,
    info: &ModelInfo,
    _: SegmentOutput,
    _: Reservation,
    _: &mut Prepare<'_>,
) -> Result<Arc<dyn BlockSource>> {
    Err(FloRastError::InvalidInput(format!(
        "esta versión de FloRast se compiló sin redes neuronales: no puede usar un modelo '{}'",
        info.arch
    )))
}

/// Arma el trabajo (se llama dentro de `Engine::spawn_prepared`).
pub fn prepare(req: &SegmentRequest, p: &mut Prepare<'_>) -> Result<MapJob> {
    if same_file(&req.output, &req.input) {
        return Err(FloRastError::InvalidInput(
            "la salida es el mismo archivo que la entrada: elija otro nombre".into(),
        ));
    }
    p.stage("modelo");
    let info = ModelInfo::read(&req.model)?;
    let weights = std::fs::metadata(&req.model)
        .map_err(|e| FloRastError::io(&req.model, e))?
        .len();
    // Los pesos en memoria ocupan lo mismo que en el archivo (f32), más el
    // doble por la copia de carga.
    let memory =
        p.memory_budget()
            .try_reserve(2 * weights)
            .ok_or_else(|| FloRastError::OutOfMemory {
                needed: 2 * weights,
                context: "los pesos del modelo: aumente el límite de memoria".into(),
            })?;
    let output = if req.probabilities {
        SegmentOutput::Probabilities
    } else {
        SegmentOutput::Classes
    };
    let source = if [RANDOM_FOREST, SVM].contains(&info.arch.as_str()) {
        pixels(req, &info, output, memory, p)?
    } else {
        tiles(req, &info, output, memory, p)?
    };
    p.stage("planificación");
    let sink = CogWriter::create(
        &req.output,
        source.spec().clone(),
        req.cog,
    )?;
    MapJob::copy(source, Box::new(sink))
}
