// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! `florast-io`: E/S ráster nativa de la nube para FloRast.
//!
//! - [`CogSource`]: lectura de COG local o remoto (HTTP(S)) como fuente de bloques.
//! - [`CogWriter`]: escritura de COG en streaming, atómica.
//!
//! Ver `docs/DESIGN.md`.

#![warn(missing_docs)]

pub mod decode;
mod guard;
pub mod preview;
pub mod read;
pub mod store;
pub mod tls;
pub mod write;

pub use guard::IoStats;
pub use preview::Preview;
pub use read::CogSource;
pub use store::StoreOptions;
pub use write::{CogOptions, CogWriter, Compression};
