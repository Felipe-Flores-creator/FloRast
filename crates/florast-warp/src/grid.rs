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
        let LonLatBox {
            west,
            south,
            east,
            north,
        } = region;
        if !(west < east && south < north) {
            return Err(FloRastError::InvalidInput(format!(
                "región vacía o invertida: {region:?}"
            )));
        }
        let t = CrsTransform::new(Crs::Epsg(4326), crs)?;
        let mut pts = Vec::with_capacity(4 * DENSIFY);
        for i in 0..DENSIFY {
            let f = i as f64 / (DENSIFY - 1) as f64;
            let lon = west + (east - west) * f;
            let lat = south + (north - south) * f;
            pts.extend([(lon, south), (lon, north), (west, lat), (east, lat)]);
        }
        t.apply(&mut pts);
        let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
        for &(x, y) in pts.iter().filter(|p| p.0.is_finite()) {
            x0 = x0.min(x);
            x1 = x1.max(x);
            y0 = y0.min(y);
            y1 = y1.max(y);
        }
        if x0 > x1 {
            return Err(FloRastError::InvalidInput(format!(
                "la región {region:?} no se puede expresar en {crs:?}"
            )));
        }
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
