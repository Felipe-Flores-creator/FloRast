// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Grillas de salida.

use florast_core::{Affine, Crs, FloRastError, RasterSpec, Result};

use crate::crs::CrsTransform;

/// Rectángulo en longitud/latitud (grados, WGS 84).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LonLatBox {
    /// Oeste.
    pub west: f64,
    /// Sur.
    pub south: f64,
    /// Este.
    pub east: f64,
    /// Norte.
    pub north: f64,
}

impl LonLatBox {
    /// Envolvente `[xmin, ymin, xmax, ymax]` de la región en `crs`.
    pub fn bounds_in(&self, crs: Crs) -> Result<[f64; 4]> {
        if !(self.west < self.east && self.south < self.north) {
            return Err(FloRastError::InvalidInput(format!(
                "región vacía o invertida: {self:?}"
            )));
        }
        project_bounds(
            &CrsTransform::new(Crs::Epsg(4326), crs)?,
            [self.west, self.south, self.east, self.north],
        )
        .ok_or_else(|| {
            FloRastError::InvalidInput(format!(
                "la región {self:?} no se puede expresar en {crs:?}"
            ))
        })
    }
}

/// Envolvente `[xmin, ymin, xmax, ymax]` de un rectángulo transformado (con
/// sus lados densificados), o `None` si ningún punto se puede transformar.
pub(crate) fn project_bounds(t: &CrsTransform, b: [f64; 4]) -> Option<[f64; 4]> {
    let mut pts = Vec::with_capacity(4 * DENSIFY);
    for i in 0..DENSIFY {
        let f = i as f64 / (DENSIFY - 1) as f64;
        let x = b[0] + (b[2] - b[0]) * f;
        let y = b[1] + (b[3] - b[1]) * f;
        pts.extend([(x, b[1]), (x, b[3]), (b[0], y), (b[2], y)]);
    }
    t.apply(&mut pts);
    let mut o = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for &(x, y) in pts.iter().filter(|p| p.0.is_finite()) {
        o = [o[0].min(x), o[1].min(y), o[2].max(x), o[3].max(y)];
    }
    (o[0] <= o[2]).then_some(o)
}

/// Hemisferio de una zona UTM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hemisphere {
    /// Norte (EPSG:326xx).
    North,
    /// Sur (EPSG:327xx).
    South,
}

/// Grilla regular orientada al norte: tamaño, georreferencia y CRS.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    /// Columnas.
    pub width: usize,
    /// Filas.
    pub height: usize,
    /// Transformación afín (esquina superior izquierda).
    pub transform: Affine,
    /// CRS.
    pub crs: Crs,
}

/// Puntos de densificación por lado al transformar un rectángulo.
const DENSIFY: usize = 64;

impl Grid {
    /// Grilla UTM de resolución `res` metros que cubre `region`, con el
    /// origen alineado a múltiplos de `res` (como `gdalwarp -tap`).
    pub fn utm(zone: u8, hemisphere: Hemisphere, res: f64, region: LonLatBox) -> Result<Self> {
        if !(1..=60).contains(&zone) {
            return Err(FloRastError::InvalidInput(format!(
                "zona UTM {zone} fuera de 1–60"
            )));
        }
        let code = match hemisphere {
            Hemisphere::North => 32600 + u32::from(zone),
            Hemisphere::South => 32700 + u32::from(zone),
        };
        Self::covering(Crs::Epsg(code), res, region)
    }

    /// Grilla en `crs` de resolución `res` (unidades del CRS) que cubre
    /// `region`, alineada a múltiplos de `res`.
    pub fn covering(crs: Crs, res: f64, region: LonLatBox) -> Result<Self> {
        if !(res.is_finite() && res > 0.0) {
            return Err(FloRastError::InvalidInput(format!(
                "resolución inválida: {res}"
            )));
        }
        let [x0, y0, x1, y1] = region.bounds_in(crs)?;
        let (xa, ya) = ((x0 / res).floor() * res, (y1 / res).ceil() * res);
        let width = ((x1 - xa) / res).ceil().max(1.0) as usize;
        let height = ((ya - y0) / res).ceil().max(1.0) as usize;
        Ok(Self {
            width,
            height,
            transform: Affine::north_up(xa, ya, res, res),
            crs,
        })
    }

    /// Especificación en esta grilla con las bandas, tipo, nodata y escala de `like`.
    pub fn spec_like(&self, like: &RasterSpec) -> RasterSpec {
        RasterSpec {
            width: self.width,
            height: self.height,
            transform: self.transform,
            crs: self.crs,
            ..like.clone()
        }
    }

    /// Grilla de una especificación existente.
    pub fn of(spec: &RasterSpec) -> Self {
        Self {
            width: spec.width,
            height: spec.height,
            transform: spec.transform,
            crs: spec.crs,
        }
    }
}
