// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! `florast-vector`: la parte vectorial de FloRast, sin GDAL ni
//! dependencias de C.
//!
//! - [`Layer`]: polígonos leídos de un GeoJSON (`Polygon`, `MultiPolygon`),
//!   en streaming y con sus atributos.
//! - [`PixelShapes`]: los polígonos llevados a la grilla de un ráster, con un
//!   rasterizado por bloques (regla del centro del píxel, como
//!   `gdal_rasterize` y las estadísticas zonales de QGIS).
//! - [`PolygonMask`]: fuente de bloques `u8` (1 dentro, 0 fuera) para recortar
//!   cualquier grafo con un polígono.
//! - [`zonal`]: estadísticas zonales por polígono (conteo, suma, media,
//!   mínimo, máximo, desviación estándar) en una sola pasada por bloques,
//!   dentro del presupuesto de memoria del motor.
//!
//! Ver `docs/DESIGN.md` §10 octies.

#![warn(missing_docs)]

pub mod geojson;
pub mod mask;
pub mod pixel;
pub mod zonal;

pub use geojson::{Feature, Layer};
pub use mask::PolygonMask;
pub use pixel::PixelShapes;
pub use zonal::{Zonal, ZonalReport, ZonalSink, ZonalStats};
