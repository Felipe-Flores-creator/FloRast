// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Clasificar un ráster píxel a píxel con un modelo clásico, como fuente de
//! bloques.
//!
//! A diferencia de [`crate::Segmentation`], no hay teselas ni mezcla: cada
//! bloque lee su ventana más el radio de las texturas y predice cada píxel
//! una vez. El resultado es idéntico bit a bit para cualquier partición en
//! bloques, porque las variables lo son ([`crate::features`]).

use std::sync::Arc;

use florast_core::{
    BlockData, BlockSource, CancelToken, DType, Element, Fetched, FloRastError, RasterSpec,
    ReadCost, ReadPlan, Reservation, Result, SourceCtx, Window, with_block,
};
use ndarray::{Array3, ArrayView1};

use crate::features::{FeatureSet, Missing};
use crate::forest::{Forest, argmax};
use crate::segment::{NODATA_CLASS, SegmentOutput};
use crate::svm::Svm;

/// Un modelo que clasifica un píxel a partir de sus variables.
pub trait PixelModel: Send + Sync {
    /// Variables que espera.
    fn features(&self) -> usize;
    /// Clases de salida.
    fn classes(&self) -> usize;
    /// Probabilidad de cada clase, en `out`; gana la mayor. Si el modelo no
    /// tiene probabilidades, un puntaje.
    fn predict(&self, x: ArrayView1<'_, f32>, out: &mut [f64]);
    /// Si [`PixelModel::predict`] da probabilidades.
    fn has_probabilities(&self) -> bool {
        true
    }
}

impl PixelModel for Svm {
    fn features(&self) -> usize {
        Svm::features(self)
    }
    fn classes(&self) -> usize {
        Svm::classes(self)
    }
    fn predict(&self, x: ArrayView1<'_, f32>, out: &mut [f64]) {
        Svm::predict(self, x, out);
    }
    fn has_probabilities(&self) -> bool {
        Svm::has_probabilities(self)
    }
}

impl PixelModel for Forest {
    fn features(&self) -> usize {
        self.features
    }
    fn classes(&self) -> usize {
        self.classes
    }
    fn predict(&self, x: ArrayView1<'_, f32>, out: &mut [f64]) {
        Forest::predict(self, x, out);
    }
}

/// Recibe fila, columna y probabilidades de un píxel (`None` = sin dato).
type Put<'a> = dyn FnMut(usize, usize, Option<&[f64]>) + 'a;

struct Inner {
    src: Arc<dyn BlockSource>,
    model: Arc<dyn PixelModel>,
    features: FeatureSet,
    output: SegmentOutput,
    spec: RasterSpec,
    /// Memoria del modelo, mientras dure el trabajo.
    _memory: Option<Reservation>,
}

/// Fuente de bloques con la clasificación de un ráster.
#[derive(Clone)]
pub struct PixelClassification(Arc<Inner>);

impl PixelClassification {
    /// Clasifica `src` con `model`. `memory` es la reserva del modelo, que se
    /// devuelve al soltar la fuente.
    pub fn new(
        src: Arc<dyn BlockSource>,
        model: Arc<dyn PixelModel>,
        features: FeatureSet,
        output: SegmentOutput,
        memory: Option<Reservation>,
    ) -> Result<Self> {
        let s = src.spec();
        if s.bands != features.bands() {
            return Err(FloRastError::InvalidInput(format!(
                "el modelo espera {} bandas y el ráster tiene {}",
                features.bands(),
                s.bands
            )));
        }
        let classes = model.classes();
        if model.features() != features.len() || !(2..=255).contains(&classes) {
            return Err(FloRastError::InvalidInput(format!(
                "el modelo usa {} variables y {classes} clases, y describe {} variables",
                model.features(),
                features.len()
            )));
        }
        if output == SegmentOutput::Probabilities && !model.has_probabilities() {
            return Err(FloRastError::InvalidInput(
                "este modelo no tiene probabilidades: se ajustan con la validación. Entrénelo \
                 con `val_fraction` mayor que 0 o con imágenes de validación"
                    .into(),
            ));
        }
        let (bands, dtype, nodata) = match output {
            SegmentOutput::Classes => (1, DType::U8, f64::from(NODATA_CLASS)),
            SegmentOutput::Probabilities => (classes, DType::F32, f64::NAN),
        };
        let mut spec = RasterSpec::new(s.width, s.height, bands, dtype, s.transform, s.crs)?;
        spec.nodata = Some(nodata);
        Ok(Self(Arc::new(Inner {
            src,
            model,
            features,
            output,
            spec,
            _memory: memory,
        })))
    }
}

impl Inner {
    fn compute(
        &self,
        block: &BlockData,
        outer: Window,
        w: Window,
        cancel: &CancelToken,
    ) -> Result<BlockData> {
        let s = self.src.spec();
        let image: Array3<f32> = with_block!(block, a => {
            if a.dim() != (s.bands, outer.height, outer.width) {
                return Err(FloRastError::internal("bloque de entrada de otro tamaño"));
            }
            a.mapv(|v| v.to_f64() as f32)
        });
        let inner = Window::new(w.col - outer.col, w.row - outer.row, w.width, w.height);
        let x = self.features.compute(image.view(), inner, Missing::of(s))?;
        drop(image);
        let classes = self.model.classes();
        let mut p = vec![0.0f64; classes];
        let mut each = |put: &mut Put<'_>| -> Result<()> {
            for (r, row) in x.outer_iter().enumerate() {
                cancel.check()?;
                for (c, px) in row.outer_iter().enumerate() {
                    if px.iter().any(|v| v.is_nan()) {
                        put(r, c, None);
                    } else {
                        self.model.predict(px, &mut p);
                        put(r, c, Some(&p));
                    }
                }
            }
            Ok(())
        };
        Ok(match self.output {
            SegmentOutput::Classes => {
                let mut out = Array3::from_elem((1, w.height, w.width), NODATA_CLASS);
                each(&mut |r, c, p| {
                    if let Some(p) = p {
                        out[[0, r, c]] = argmax(p) as u8;
                    }
                })?;
                BlockData::U8(out)
            }
            SegmentOutput::Probabilities => {
                let mut out = Array3::from_elem((classes, w.height, w.width), f32::NAN);
                each(&mut |r, c, p| {
                    for (k, v) in p.into_iter().flatten().enumerate() {
                        out[[k, r, c]] = *v as f32;
                    }
                })?;
                BlockData::F32(out)
            }
        })
    }
}

impl BlockSource for PixelClassification {
    fn spec(&self) -> &RasterSpec {
        &self.0.spec
    }

    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        let s = &self.0;
        let input = s.src.spec();
        let outer = s.features.outer(window, input.width, input.height);
        let inner = s.src.plan(outer, ctx)?;
        let c = inner.cost();
        let out = (window.pixels() * s.spec.bands * s.spec.dtype.size_bytes()) as u64;
        let image = (outer.pixels() * input.bands * 4) as u64;
        Ok(Box::new(Plan {
            job: Arc::clone(s),
            window,
            outer,
            inner,
            cost: ReadCost {
                load: c.load,
                decoded: c.decoded + out + image + s.features.cost(window, outer),
            },
        }))
    }
}

struct Plan {
    job: Arc<Inner>,
    window: Window,
    outer: Window,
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
            job,
            window,
            outer,
            inner,
            ..
        } = *self;
        let part = inner.start(load);
        Box::pin(async move {
            Ok(Box::new(Ready {
                part: part.await?,
                job,
                window,
                outer,
            }) as Box<dyn Fetched>)
        })
    }
}

struct Ready {
    job: Arc<Inner>,
    window: Window,
    outer: Window,
    part: Box<dyn Fetched>,
}

impl Fetched for Ready {
    fn decode(self: Box<Self>, cancel: &CancelToken) -> Result<BlockData> {
        let block = self.part.decode(cancel)?;
        self.job.compute(&block, self.outer, self.window, cancel)
    }
}
