// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! `florast-lidar`: nubes de puntos LAS/LAZ → ráster, con memoria acotada.
//!
//! Una nube puede tener miles de millones de puntos en cualquier orden, y el
//! ráster de salida se escribe por bloques. El puente es un índice temporal
//! en disco ([`spill`]):
//!
//! 1. **Lectura** (una sola pasada por archivo): los puntos se leen por
//!    lotes, se filtran y se guardan, como celda + valor (8 bytes), agrupados
//!    por bloque de salida.
//! 2. **Cálculo** (por el motor, en paralelo): cada bloque recorre solo sus
//!    puntos con un buffer fijo y los resume en sus celdas.
//!
//! La memoria depende del límite elegido y del tamaño de bloque; nunca del
//! número de puntos. El costo es espacio temporal en disco: 8 bytes por punto
//! usado, junto a la salida, que se borra al terminar, fallar o cancelar.

#![warn(missing_docs)]

pub mod crs;
pub mod reader;
pub mod spill;
pub mod to_raster;

pub use to_raster::{Attribute, LidarReport, LidarRequest, PointStat, Returns, prepare};
