// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Máscara de polígonos como fuente de bloques.

use std::sync::Arc;

use florast_core::{
    BlockData, BlockSource, CancelToken, DType, Fetched, RasterSpec, ReadCost, ReadPlan,
    Reservation, Result, SourceCtx, Window,
};
use futures::FutureExt;
use futures::future::BoxFuture;

use crate::pixel::{PixelShapes, Scratch};

/// Fuente `u8` de una banda en la grilla de un ráster: 1 donde el centro
/// del píxel cae dentro de algún polígono, 0 fuera. No lee nada: cada bloque
/// se rasteriza al decodificarse, y su memoria es la del bloque (1 byte por
/// píxel) más la de trabajo del rasterizado.
///
/// Uso típico: `valor.mask(&Raster::source(Arc::new(mascara), 0)?)` deja sin
/// dato todo lo que queda fuera.
pub struct PolygonMask {
    shapes: Arc<PixelShapes>,
    spec: RasterSpec,
    /// Mientras viva la máscara, la memoria de las geometrías sigue
    /// reservada en el presupuesto del motor.
    _geometry: Option<Arc<Reservation>>,
}

impl PolygonMask {
    /// Crea la máscara sobre la grilla de `like` (que debe ser la de los
    /// polígonos de `shapes`).
    pub fn new(
        shapes: Arc<PixelShapes>,
        like: &RasterSpec,
        geometry: Option<Arc<Reservation>>,
    ) -> Result<Self> {
        let spec = RasterSpec::new(
            like.width,
            like.height,
            1,
            DType::U8,
            like.transform,
            like.crs,
        )?;
        Ok(Self {
            shapes,
            spec,
            _geometry: geometry,
        })
    }
}

impl BlockSource for PolygonMask {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }

    fn plan(&self, window: Window, _ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(MaskPlan {
            shapes: Arc::clone(&self.shapes),
            window,
        }))
    }
}

struct MaskPlan {
    shapes: Arc<PixelShapes>,
    window: Window,
}

impl ReadPlan for MaskPlan {
    fn cost(&self) -> ReadCost {
        ReadCost {
            load: 0,
            decoded: self.window.pixels() as u64 + Scratch::cost(self.shapes.max_edges()),
        }
    }

    fn start(self: Box<Self>, _load: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        futures::future::ready(Ok(self as Box<dyn Fetched>)).boxed()
    }
}

impl Fetched for MaskPlan {
    fn decode(self: Box<Self>, cancel: &CancelToken) -> Result<BlockData> {
        let w = self.window;
        let mut out = BlockData::try_filled::<u8>(1, w.height, w.width, 0)?;
        let BlockData::U8(a) = &mut out else {
            return Err(florast_core::FloRastError::internal("tipo de bloque"));
        };
        let mut sc = Scratch::default();
        for (k, i) in self.shapes.touching(w).enumerate() {
            if k % 64 == 0 {
                cancel.check()?;
            }
            self.shapes.spans(i, w, &mut sc, |r, c0, c1| {
                for c in c0..c1 {
                    a[[0, r, c]] = 1;
                }
            });
        }
        Ok(out)
    }
}
