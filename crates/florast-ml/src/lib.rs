//! `florast-ml`: GeoIA en FloRast, en Rust puro y con memoria acotada.
//!
//! Fase 1 (datos), ver `docs/DESIGN.md` §10 terdecies:
//!
//! - [`ChipGrid`]: teselas cuadradas (chips) con solape que cubren el ráster.
//! - [`SpatialSplit`]: división train/val/test por bloques espaciales; un
//!   chip nunca comparte píxeles con otro de distinta división.
//! - [`Labels`]: polígonos de un GeoJSON con su clase, llevados a máscara
//!   (`u8`, 0 = fondo) o a cajas por chip.
//! - [`D4`]: aumentos geométricos (giros de 90° y espejos) aplicados igual a
//!   la imagen, la máscara y las cajas.
//! - [`read_chip`]: lee un chip de cualquier [`florast_core::BlockSource`]
//!   reservando su memoria en el presupuesto del motor.
//! - [`plan_dataset`]: la lista de chips (ventana y división) sin leer píxeles.

#![warn(missing_docs)]

pub mod augment;
pub mod chip;
pub mod dataset;
pub mod grid;
pub mod labels;
pub mod split;

pub use augment::D4;
pub use chip::{Chip, chip_bytes, read_chip};
pub use dataset::{ChipRef, DatasetOptions, plan_dataset};
pub use grid::ChipGrid;
pub use labels::{BoxLabel, Labels};
pub use split::{SpatialSplit, Split};
