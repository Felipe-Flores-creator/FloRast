// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Descripción de un ráster: dimensiones, tipo, georreferencia.

use crate::dtype::DType;
use crate::error::{FloRastError, Result};
use crate::grid::Window;

/// Transformación afín al estilo GDAL:
/// `x = c[0] + col·c[1] + row·c[2]`, `y = c[3] + col·c[4] + row·c[5]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Affine(pub [f64; 6]);

impl Affine {
    /// Grilla orientada al norte con origen en la esquina superior izquierda.
    pub fn north_up(origin_x: f64, origin_y: f64, pixel_width: f64, pixel_height: f64) -> Self {
        Self([
            origin_x,
            pixel_width,
            0.0,
            origin_y,
            0.0,
            -pixel_height.abs(),
        ])
    }

    /// `true` si no tiene rotación.
    pub fn is_north_up(&self) -> bool {
        self.0[2] == 0.0 && self.0[4] == 0.0
    }

    /// Transformación de una ventana (su píxel (0,0) es el `window.col/row`).
    pub fn for_window(&self, w: &Window) -> Self {
        let c = self.0;
        let (col, row) = (w.col as f64, w.row as f64);
        Self([
            c[0] + col * c[1] + row * c[2],
            c[1],
            c[2],
            c[3] + col * c[4] + row * c[5],
            c[4],
            c[5],
        ])
    }
}

/// Sistema de referencia de coordenadas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Crs {
    /// Código EPSG.
    Epsg(u32),
    /// Desconocido o no declarado.
    Unknown,
}

/// Escala y desplazamiento por banda: `valor_físico = dn · scale + offset`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScaleOffset {
    /// Factor de escala.
    pub scale: f64,
    /// Desplazamiento.
    pub offset: f64,
}

impl Default for ScaleOffset {
    fn default() -> Self {
        Self {
            scale: 1.0,
            offset: 0.0,
        }
    }
}

/// Especificación de un ráster.
#[derive(Debug, Clone, PartialEq)]
pub struct RasterSpec {
    /// Columnas.
    pub width: usize,
    /// Filas.
    pub height: usize,
    /// Bandas.
    pub bands: usize,
    /// Tipo de dato.
    pub dtype: DType,
    /// Valor nodata.
    pub nodata: Option<f64>,
    /// Georreferencia.
    pub transform: Affine,
    /// CRS.
    pub crs: Crs,
    /// Escala/desplazamiento por banda (longitud = `bands`).
    pub scale_offset: Vec<ScaleOffset>,
}

impl RasterSpec {
    /// Crea una especificación sin escala ni nodata.
    pub fn new(
        width: usize,
        height: usize,
        bands: usize,
        dtype: DType,
        transform: Affine,
        crs: Crs,
    ) -> Result<Self> {
        let s = Self {
            width,
            height,
            bands,
            dtype,
            nodata: None,
            transform,
            crs,
            scale_offset: vec![ScaleOffset::default(); bands],
        };
        s.validate()?;
        Ok(s)
    }

    /// Fija el valor nodata.
    pub fn with_nodata(mut self, nodata: Option<f64>) -> Self {
        self.nodata = nodata;
        self
    }

    /// Comprueba la coherencia interna.
    pub fn validate(&self) -> Result<()> {
        if self.width == 0 || self.height == 0 || self.bands == 0 {
            return Err(FloRastError::InvalidInput(format!(
                "dimensiones vacías: {}×{}×{} bandas",
                self.width, self.height, self.bands
            )));
        }
        if self.scale_offset.len() != self.bands {
            return Err(FloRastError::InvalidInput(format!(
                "se esperaban {} pares escala/desplazamiento y hay {}",
                self.bands,
                self.scale_offset.len()
            )));
        }
        if !self.transform.0.iter().all(|v| v.is_finite()) {
            return Err(FloRastError::InvalidInput(
                "la transformación afín contiene valores no finitos".into(),
            ));
        }
        Ok(())
    }

    /// `true` si `other` cubre exactamente la misma grilla de píxeles.
    pub fn same_grid(&self, other: &RasterSpec) -> bool {
        self.width == other.width
            && self.height == other.height
            && self.crs == other.crs
            && self
                .transform
                .0
                .iter()
                .zip(other.transform.0.iter())
                .all(|(a, b)| (a - b).abs() <= 1e-9 * a.abs().max(1.0))
    }
}
