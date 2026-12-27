// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! `florast-warp`: reproyección por bloque de salida, remuestreo y mosaico.
//!
//! - [`Grid`]: grilla de salida (p. ej. UTM a 10 m que cubre una región).
//! - [`Warp`]: una fuente vista en otra grilla, leyendo solo la ventana de
//!   origen que cada bloque necesita.
//! - [`Mosaic`]: varias fuentes en la misma grilla; gana la primera con dato.
//! - [`merge`]: el trabajo completo "varios archivos → un COG".
//! - [`CrsTransform`]: transformaciones entre CRS EPSG (sobre `proj-core`).

#![warn(missing_docs)]

pub mod crs;
pub mod grid;
pub mod merge;
pub mod mosaic;
pub mod warp;

pub use crs::CrsTransform;
pub use grid::{Grid, Hemisphere, LonLatBox};
pub use merge::{MosaicReport, MosaicRequest};
pub use mosaic::{Mosaic, Rule};
pub use warp::{MAX_ERROR_PX, Resampling, Warp, WarpOptions};
