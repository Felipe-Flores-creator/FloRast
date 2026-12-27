// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! `florast-core`: núcleo de FloRast.
//!
//! Tipos ráster ([`RasterSpec`], [`ChunkGrid`], [`BlockData`]), modelo de
//! errores ([`FloRastError`]), cancelación ([`CancelToken`]), progreso
//! ([`Progress`]), presupuesto de memoria ([`MemoryBudget`]), caché de
//! teselas ([`TileCache`]), motor de ejecución por bloques ([`Engine`]) y
//! grafo diferido de operaciones ([`Raster`], [`map_job`]).
//! Ver `docs/DESIGN.md`.

#![warn(missing_docs)]

pub mod adapt;
pub mod block;
pub mod cache;
pub mod cancel;
pub mod compute;
pub mod dtype;
pub mod engine;
pub mod error;
pub mod graph;
pub mod grid;
pub mod memory;
pub mod panic;
pub mod progress;
pub mod spec;
pub mod stack;

pub use adapt::Upsample;
pub use block::{Block, BlockData};
pub use cache::{
    CacheStats, CachedTile, TileCache, TileFuture, TileKey, TileResult, await_tile, next_source_id,
    share_tile,
};
pub use cancel::CancelToken;
pub use compute::ComputePool;
pub use dtype::{DType, Element};
pub use engine::{
    BlockCtx, BlockEncoder, BlockSink, BlockSource, Engine, EngineOptions, Fetched, JobHandle,
    JobOutput, MapFn, MapJob, Prepare, PrepareFn, ReadCost, ReadPlan, RunOptions, ScratchFn,
    SourceCtx, StageTimes, default_compute_threads,
};
pub use error::{FloRastError, Result};
pub use graph::{FocalCtx, FocalKernel, GraphInfo, PixelFn, Raster, Reducer, map_job};
pub use grid::{ChunkGrid, Window};
pub use memory::{MemoryBudget, MemoryLimit, Reclaim, Reservation, SystemMemory};
pub use progress::{Progress, ProgressFn};
pub use spec::{Affine, Crs, RasterSpec, ScaleOffset};
pub use stack::{Combine, Stack, fill_block, sequential_plan};
