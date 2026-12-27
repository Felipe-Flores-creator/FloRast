// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Mosaico de fuentes en la misma grilla.

use std::sync::Arc;

use florast_core::{
    BlockData, BlockSource, Combine, Element, FloRastError, RasterSpec, ReadPlan, Reservation,
    Result, SourceCtx, Window, fill_block, sequential_plan, with_block,
};
use ndarray::{Array3, ArrayView3};

/// Qué valor queda donde varias fuentes tienen dato.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Rule {
    /// El de la primera fuente (en orden de prioridad). Con varias bandas se
    /// decide por píxel completo: nunca se mezclan bandas de dos fuentes.
    #[default]
    First,
    /// El menor, banda a banda.
    Min,
    /// El mayor, banda a banda.
    Max,
}

/// Mosaico de fuentes que comparten grilla, bandas, tipo y nodata.
pub struct Mosaic {
    sources: Vec<Arc<dyn BlockSource>>,
    spec: RasterSpec,
    rule: Rule,
    _memory: Option<Reservation>,
}

impl Mosaic {
    /// Crea el mosaico (`sources` en orden de prioridad, no vacío) con la
    /// regla [`Rule::First`].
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
        Ok(Self {
            sources,
            spec,
            rule: Rule::First,
            _memory: None,
        })
    }

    /// Cambia la regla para las zonas con varias fuentes.
    pub fn with_rule(mut self, rule: Rule) -> Self {
        self.rule = rule;
        self
    }

    /// Guarda una reserva del presupuesto mientras viva el mosaico (las
    /// cabeceras de los archivos abiertos).
    pub fn with_memory(mut self, memory: Reservation) -> Self {
        self._memory = Some(memory);
        self
    }
}

impl BlockSource for Mosaic {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }

    /// Solo participan las fuentes que tocan el bloque, y se leen y
    /// superponen **una a una** (memoria `máx(carga) + máx(decodificado) +
    /// salida`, ver [`florast_core::sequential_plan`]): el costo no crece con
    /// el número de fuentes.
    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        let combine = Arc::new(Overlay {
            nodata: self.spec.nodata,
            rule: self.rule,
        });
        // Un tipo entero sin nodata no puede expresar "aquí no hay dato": la
        // primera fuente lo cubre todo y no se puede descartar ninguna.
        if self.spec.nodata.is_none() && !self.spec.dtype.is_float() {
            return sequential_plan(&self.sources, &self.spec, window, ctx, combine);
        }
        let touching: Vec<_> = self
            .sources
            .iter()
            .filter(|s| s.may_touch(window))
            .cloned()
            .collect();
        sequential_plan(&touching, &self.spec, window, ctx, combine)
    }

    fn may_touch(&self, window: Window) -> bool {
        self.sources.iter().any(|s| s.may_touch(window))
    }
}

struct Overlay {
    nodata: Option<f64>,
    rule: Rule,
}

impl Combine for Overlay {
    fn init(&self, spec: &RasterSpec, window: Window) -> Result<BlockData> {
        fill_block(spec, window, spec.nodata.unwrap_or(f64::NAN))
    }

    fn add(&self, acc: &mut BlockData, member: usize, block: &BlockData) -> Result<()> {
        with_block!(acc, a => self.overlay(a, block, member))
    }
}

fn is_nodata(v: f64, nodata: Option<f64>) -> bool {
    match nodata {
        Some(nd) if !nd.is_nan() => v == nd,
        _ => v.is_nan(),
    }
}

impl Overlay {
    fn overlay<T: Element>(
        &self,
        dst: &mut Array3<T>,
        src: &BlockData,
        member: usize,
    ) -> Result<()> {
        let s =
            T::view(src).ok_or_else(|| FloRastError::internal("tipos distintos en el mosaico"))?;
        if s.dim() != dst.dim() {
            return Err(FloRastError::internal("formas distintas en el mosaico"));
        }
        if member == 0 {
            // Se copia sobre el bloque ya reservado (clonar costaría otro
            // bloque de memoria, que el plan no cuenta).
            dst.assign(&s);
            return Ok(());
        }
        let nd = self.nodata;
        match self.rule {
            Rule::First if s.dim().0 > 1 => first_by_pixel(dst, &s, nd),
            Rule::First => {
                for (d, v) in dst.iter_mut().zip(s.iter()) {
                    if is_nodata(d.to_f64(), nd) {
                        *d = *v;
                    }
                }
            }
            Rule::Min | Rule::Max => {
                let max = self.rule == Rule::Max;
                for (d, v) in dst.iter_mut().zip(s.iter()) {
                    let (a, b) = (d.to_f64(), v.to_f64());
                    let better = if max { b > a } else { b < a };
                    if !is_nodata(b, nd) && (is_nodata(a, nd) || better) {
                        *d = *v;
                    }
                }
            }
        }
        Ok(())
    }
}

/// Copia todas las bandas de los píxeles que en `dst` no tienen dato en
/// ninguna banda.
fn first_by_pixel<T: Element>(dst: &mut Array3<T>, src: &ArrayView3<'_, T>, nd: Option<f64>) {
    let (bands, rows, cols) = dst.dim();
    for r in 0..rows {
        for c in 0..cols {
            if (0..bands).all(|b| is_nodata(dst[[b, r, c]].to_f64(), nd)) {
                for b in 0..bands {
                    dst[[b, r, c]] = src[[b, r, c]];
                }
            }
        }
    }
}
