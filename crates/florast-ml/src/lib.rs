// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! `florast-ml`: GeoIA en FloRast, en Rust puro y con memoria acotada.
//!
//! Fase 1 (datos), ver `docs/DESIGN.md` §10 terdecies:
//!
//! - [`ChipGrid`]: teselas cuadradas (chips) con solape que cubren el ráster.
//! - [`SpatialSplit`]: división train/val/test por bloques espaciales; un
//!   chip nunca comparte píxeles con otro de distinta división.
//! - [`Labels`]: polígonos de un GeoJSON con su clase, llevados a máscara
//!   (`u8`, 0 = fondo) o a cajas por chip.
//! - [`D4`]: aumentos geométricos (giros de 90° y espejos) aplicados igual a
//!   la imagen, la máscara y las cajas.
//! - [`read_chip`]: lee un chip de cualquier [`florast_core::BlockSource`]
//!   reservando su memoria en el presupuesto del motor.
//! - [`plan_dataset`]: la lista de chips (ventana y división) sin leer píxeles.
//!
//! Fase 2 (inferencia de segmentación), §10 quattuordecies:
//!
//! - [`Segmentation`]: fuente de bloques que segmenta cualquier ráster por
//!   teselas con solape y ventana de Hann, con resultado idéntico para
//!   cualquier partición en bloques; el modelo es cualquier [`Segmenter`].
//! - `UNetModel` (feature `nn`): U-Net en burn (backend Flex, Rust puro),
//!   que carga pesos safetensors de PyTorch.
//! - `ResUNetModel` (feature `nn`): U-Net con encoder ResNet-18/34 que
//!   carga los pesos preentrenados de torchvision.
//! - [`ModelInfo`]: bandas, normalización y clases guardadas en el propio
//!   archivo del modelo; `prepare_segment` (feature `nn`) segmenta un COG
//!   entero y escribe otro COG.
//!
//! Fase 3 (entrenamiento, feature `nn`): `train` es el bucle y
//! `fit_segmenter` el camino completo, de rásteres y GeoJSON a un modelo.
//!
//! Fase 4 (detección con cajas):
//!
//! - [`detect`]: anclas, decodificación, NMS y redimensionado de RetinaNet
//!   (torchvision), en Rust puro.
//! - `RetinaNetModel` (feature `nn`): ResNet-50 + FPN que carga los pesos de
//!   DeepForest.

//!
//! Modelos clásicos (Random Forest, SVM), §10 octodecies, sin burn:
//!
//! - [`FeatureSet`]: variables de cada píxel (bandas, índices, texturas),
//!   las mismas al entrenar y al aplicar.
//! - [`sample_pixels`]: muestra de píxeles etiquetados, repartida entre
//!   polígonos, con memoria fija y sin fuga entre divisiones.
//! - [`Forest`]: Random Forest; [`PixelClassification`] lo aplica por bloques.
//! - [`Svm`]: máquina de vectores de soporte, lineal o RBF.
//! - `fit_classifier` (feature `classic`): de rásteres y GeoJSON a un modelo.
//! - `images` (feature `classic`): abrir imágenes y etiquetas.

#![warn(missing_docs)]

pub mod augment;
pub mod chip;
pub mod dataset;
pub mod detect;
pub mod features;
pub mod classify;
#[cfg(feature = "classic")]
pub mod fit_classifier;
pub mod forest;
#[cfg(feature = "nn")]
pub mod fit;
#[cfg(feature = "nn")]
pub mod fit_detector;
pub mod grid;
#[cfg(feature = "classic")]
pub mod images;
#[cfg(feature = "classic")]
pub mod job;
pub mod labels;
pub mod metrics;
pub mod modelfile;
pub mod sampling;
pub mod segment;
pub mod split;
pub mod svm;
#[cfg(feature = "nn")]
pub mod model;
#[cfg(feature = "nn")]
pub mod resnet;
#[cfg(feature = "nn")]
pub mod resunet;
#[cfg(feature = "nn")]
pub mod retinanet;
#[cfg(feature = "nn")]
pub mod train;
#[cfg(feature = "nn")]
pub mod unet;

pub use augment::D4;
pub use chip::{Chip, chip_bytes, read_chip, read_chip_with};
pub use dataset::{ChipRef, DatasetOptions, plan_dataset};
pub use detect::{
    DetectMetrics, DetectOptions, Detection, Outline, evaluate_boxes, match_boxes, to_geojson,
    to_geojson_with,
};
#[cfg(feature = "nn")]
pub use fit_detector::{
    DetectorEpoch, DetectorOptions, DetectorReport, detector_info, fit_detector,
};
#[cfg(feature = "nn")]
pub use fit::{Arch, FitOptions, FitProgress, FitReport, fit_segmenter};
pub use classify::{PixelClassification, PixelModel};
#[cfg(feature = "classic")]
pub use fit_classifier::{
    ClassicModel, ClassifierOptions, ClassifierReport, FitResources, RANDOM_FOREST, SVM, fit_classifier, load_classic, load_forest, load_svm,
    save_forest, save_svm,
};
pub use forest::{Forest, ForestOptions};
pub use features::{Feature, FeatureSet, Missing};
pub use grid::ChipGrid;
#[cfg(feature = "classic")]
pub use images::FitImage;
#[cfg(feature = "nn")]
pub use job::load_model;
#[cfg(feature = "classic")]
pub use job::{SegmentRequest, prepare as prepare_segment};
#[cfg(feature = "nn")]
pub use model::{SegModel, SegNet};
#[cfg(feature = "nn")]
pub use retinanet::RetinaNetModel;
#[cfg(feature = "nn")]
pub use resunet::{ResUNetConfig, ResUNetModel};
pub use labels::{BoxLabel, Labels, class_values};
pub use metrics::{ClassMetrics, Confusion};
pub use modelfile::{ClassicInfo, ModelInfo};
pub use sampling::{
    PixelData, PixelImage, PixelSplit, SampleOptions, SampleSet, Unlabeled, sample_pixels,
};
pub use segment::{NODATA_CLASS, SegmentOptions, SegmentOutput, Segmentation, Segmenter};
pub use svm::{Kernel, Svm, SvmOptions};
pub use split::{SpatialSplit, Split};
#[cfg(feature = "nn")]
pub use train::{
    ChipSamples, EpochReport, Sample, Samples, TrainOptions, Trained, evaluate, max_batch, train,
    train_bytes,
};
#[cfg(feature = "nn")]
pub use unet::{UNetConfig, UNetModel};
