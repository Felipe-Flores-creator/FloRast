//! Mosaico de fuentes en la misma grilla: gana la primera con dato.

use std::sync::Arc;

use florast_core::{
    BlockData, BlockSource, Combine, Element, FloRastError, RasterSpec, ReadPlan, Result,
    SourceCtx, Window, fill_block, sequential_plan, with_block,
};
use ndarray::Array3;

/// Mosaico: por píxel y banda, el valor de la primera fuente (en orden de
/// prioridad) que tiene dato. Todas las fuentes deben compartir grilla,
/// bandas, tipo y nodata.
pub struct Mosaic {
    sources: Vec<Arc<dyn BlockSource>>,
    spec: RasterSpec,
}

impl Mosaic {
    /// Crea el mosaico (`sources` en orden de prioridad, no vacío).
    pub fn new(sources: Vec<Arc<dyn BlockSource>>) -> Result<Self> {
        let first = sources
            .first()
            .ok_or_else(|| FloRastError::InvalidInput("mosaico sin fuentes".into()))?;
        let spec = first.spec().clone();
        for (i, s) in sources.iter().enumerate().skip(1) {
            let o = s.spec();
            let nd_eq = match (o.nodata, spec.nodata) {
                (Some(a), Some(b)) => a == b || (a.is_nan() && b.is_nan()),
                (None, None) => true,
                _ => false,
            };
            if !o.same_grid(&spec) || o.bands != spec.bands || o.dtype != spec.dtype || !nd_eq {
                return Err(FloRastError::InvalidInput(format!(
                    "la fuente {i} del mosaico no coincide con la primera en grilla, bandas, tipo o nodata"
                )));
            }
        }
        Ok(Self { sources, spec })
    }
}

impl BlockSource for Mosaic {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }

    /// Las fuentes se leen y superponen **una a una** (memoria
    /// `máx(carga) + máx(decodificado) + salida`, ver
    /// [`florast_core::sequential_plan`]).
    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        sequential_plan(
            &self.sources,
            &self.spec,
            window,
            ctx,
            Arc::new(FirstValid(self.spec.nodata)),
        )
    }
}

/// Gana la primera fuente con dato (el campo es el nodata del mosaico).
struct FirstValid(Option<f64>);

impl Combine for FirstValid {
    fn init(&self, spec: &RasterSpec, window: Window) -> Result<BlockData> {
        fill_block(spec, window, spec.nodata.unwrap_or(f64::NAN))
    }

    fn add(&self, acc: &mut BlockData, member: usize, block: &BlockData) -> Result<()> {
        if member == 0 {
            // Sin nodata declarado en un tipo entero todo es válido: la
            // primera fuente lo cubre todo.
            if acc.dim() != block.dim() {
                return Err(FloRastError::internal("formas distintas en el mosaico"));
            }
            *acc = block.clone();
            return Ok(());
        }
        with_block!(acc, a => overlay(a, block, self.0))
    }
}

fn is_nodata(v: f64, nodata: Option<f64>) -> bool {
    match nodata {
        Some(nd) if !nd.is_nan() => v == nd,
        _ => v.is_nan(),
    }
}

fn overlay<T: Element>(dst: &mut Array3<T>, src: &BlockData, nodata: Option<f64>) -> Result<()> {
    let s = T::view(src).ok_or_else(|| FloRastError::internal("tipos distintos en el mosaico"))?;
    if s.dim() != dst.dim() {
        return Err(FloRastError::internal("formas distintas en el mosaico"));
    }
    for (d, v) in dst.iter_mut().zip(s.iter()) {
        if is_nodata(d.to_f64(), nodata) && !is_nodata(v.to_f64(), nodata) {
            *d = *v;
        }
    }
    Ok(())
}
