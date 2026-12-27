// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! `florast-ops`: operaciones ráster sobre el grafo diferido de
//! `florast-core` ([`florast_core::Raster`]).
//!
//! - [`index`]: índices espectrales (NDVI, NDWI, EVI, NBR).
//! - [`mask`]: máscaras por banda de calidad (SCL), valores y rangos.
//! - [`reclass`]: reclasificación por rangos.
//! - [`focal`]: pendiente y orientación (Horn) y estadísticas móviles.
//! - [`reduce`]: reducciones temporales (mediana, media, percentiles,
//!   mínimo, máximo, conteo).
//!
//! [`ndvi`] (función de mapeo de la Fase 1, sin grafo) se conserva como
//! referencia para medir la fusión.

#![warn(missing_docs)]

pub mod focal;
pub mod index;
pub mod mask;
pub mod reclass;
pub mod reduce;

use std::sync::Arc;

use florast_core::{BlockData, DType, FloRastError, MapFn, RasterSpec, ScaleOffset};

/// Especificación de una salida de `bands` bandas en la grilla de `like`.
/// Flotantes: nodata NaN; enteros: el `nodata` dado.
pub fn output_spec(
    like: &RasterSpec,
    bands: usize,
    dtype: DType,
    nodata: Option<f64>,
) -> RasterSpec {
    RasterSpec {
        bands,
        dtype,
        nodata: if dtype.is_float() {
            Some(nodata.unwrap_or(f64::NAN))
        } else {
            nodata
        },
        scale_offset: vec![ScaleOffset::default(); bands],
        ..like.clone()
    }
}

/// Parámetros de NDVI.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NdviParams {
    /// Escala/desplazamiento de la banda roja (DN → reflectancia).
    pub red: ScaleOffset,
    /// Escala/desplazamiento de la banda NIR.
    pub nir: ScaleOffset,
    /// Nodata de la banda roja (en DN).
    pub red_nodata: Option<f64>,
    /// Nodata de la banda NIR (en DN).
    pub nir_nodata: Option<f64>,
}

impl NdviParams {
    /// Toma escala, desplazamiento y nodata de las especificaciones (banda 0).
    pub fn from_specs(red: &RasterSpec, nir: &RasterSpec) -> Self {
        Self {
            red: red.scale_offset.first().copied().unwrap_or_default(),
            nir: nir.scale_offset.first().copied().unwrap_or_default(),
            red_nodata: red.nodata,
            nir_nodata: nir.nodata,
        }
    }
}

/// Filas entre consultas del token de cancelación.
const CANCEL_CHECK_ROWS: usize = 32;

fn is_nodata(v: f64, nodata: Option<f64>) -> bool {
    match nodata {
        Some(nd) if nd.is_nan() => v.is_nan(),
        Some(nd) => v == nd,
        None => false,
    }
}

/// NDVI = (NIR − R) / (NIR + R), con R y NIR en reflectancia
/// (`dn · scale + offset`), calculado en `f64` y guardado en `f32`.
///
/// Entradas: `[rojo, nir]` (banda 0 de cada una). Salida: `f32`, una banda;
/// `NaN` donde alguna entrada es nodata o el denominador es 0.
pub fn ndvi(p: NdviParams) -> MapFn {
    Arc::new(move |inputs, ctx| {
        let [red, nir] = inputs else {
            return Err(FloRastError::InvalidInput(format!(
                "NDVI necesita 2 entradas (rojo, NIR) y recibió {}",
                inputs.len()
            )));
        };
        let r = red.data.band_to_f64(0)?;
        let n = nir.data.band_to_f64(0)?;
        let (rows, cols) = r.dim();
        let mut out = match BlockData::try_filled::<f32>(1, rows, cols, f32::NAN)? {
            BlockData::F32(a) => a,
            _ => return Err(FloRastError::internal("tipo de bloque")),
        };
        for row in 0..rows {
            if row % CANCEL_CHECK_ROWS == 0 {
                ctx.cancel.check()?;
            }
            for col in 0..cols {
                let (dr, dn) = (r[[row, col]], n[[row, col]]);
                if is_nodata(dr, p.red_nodata) || is_nodata(dn, p.nir_nodata) {
                    continue;
                }
                let rr = dr * p.red.scale + p.red.offset;
                let nn = dn * p.nir.scale + p.nir.offset;
                let den = nn + rr;
                if den != 0.0 {
                    out[[0, row, col]] = ((nn - rr) / den) as f32;
                }
            }
        }
        Ok(BlockData::F32(out))
    })
}

/// Especificación de salida de NDVI a partir de la de la banda roja.
pub fn ndvi_output_spec(red: &RasterSpec) -> RasterSpec {
    RasterSpec {
        bands: 1,
        dtype: DType::F32,
        nodata: Some(f64::NAN),
        scale_offset: vec![ScaleOffset::default()],
        ..red.clone()
    }
}
