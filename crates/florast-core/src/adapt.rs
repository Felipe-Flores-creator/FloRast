// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Adaptadores de fuentes.
//!
//! [`Upsample`]: lee una fuente en una grilla `k` veces más fina, alineada
//! con la original, repitiendo cada píxel `k × k` veces (vecino más cercano).
//! Es exacto para ese caso (p. ej. la banda SCL de Sentinel-2 a 20 m sobre la
//! grilla de 10 m del mismo granulo). La reproyección general es la Fase 4.

use std::sync::Arc;

use futures::FutureExt;
use futures::future::BoxFuture;
use ndarray::Array3;

use crate::block::BlockData;
use crate::cancel::CancelToken;
use crate::dtype::Element;
use crate::engine::{BlockSource, Fetched, ReadCost, ReadPlan, SourceCtx};
use crate::error::{FloRastError, Result};
use crate::grid::Window;
use crate::memory::Reservation;
use crate::spec::{Affine, RasterSpec};
use crate::with_block;

/// Fuente vista en una grilla `factor` veces más fina (vecino más cercano).
pub struct Upsample {
    inner: Arc<dyn BlockSource>,
    factor: usize,
    spec: RasterSpec,
}

impl Upsample {
    /// Crea el adaptador (`factor ≥ 1`).
    pub fn new(inner: Arc<dyn BlockSource>, factor: usize) -> Result<Self> {
        if factor == 0 {
            return Err(FloRastError::InvalidInput("factor de remuestreo 0".into()));
        }
        let s = inner.spec();
        let (width, height) = s
            .width
            .checked_mul(factor)
            .zip(s.height.checked_mul(factor))
            .ok_or_else(|| {
                FloRastError::InvalidInput("ráster remuestreado demasiado grande".into())
            })?;
        let t = s.transform.0;
        let f = factor as f64;
        let spec = RasterSpec {
            width,
            height,
            transform: Affine([t[0], t[1] / f, t[2] / f, t[3], t[4] / f, t[5] / f]),
            ..s.clone()
        };
        Ok(Self {
            inner,
            factor,
            spec,
        })
    }

    /// Ventana de la fuente original que cubre `w`.
    fn inner_window(&self, w: Window) -> Window {
        let f = self.factor;
        let c0 = w.col / f;
        let r0 = w.row / f;
        let c1 = (w.col + w.width).div_ceil(f);
        let r1 = (w.row + w.height).div_ceil(f);
        Window::new(c0, r0, c1 - c0, r1 - r0)
    }
}

impl BlockSource for Upsample {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }

    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        let iw = self.inner_window(window);
        let plan = self.inner.plan(iw, ctx)?;
        let out = (window.pixels() * self.spec.bands * self.spec.dtype.size_bytes()) as u64;
        Ok(Box::new(UpPlan {
            plan,
            window,
            inner: iw,
            factor: self.factor,
            out,
        }))
    }
}

struct UpPlan {
    plan: Box<dyn ReadPlan>,
    window: Window,
    inner: Window,
    factor: usize,
    out: u64,
}

impl ReadPlan for UpPlan {
    fn cost(&self) -> ReadCost {
        let c = self.plan.cost();
        // El bloque original y el ampliado viven a la vez al decodificar.
        ReadCost {
            load: c.load,
            decoded: c.decoded + self.out,
        }
    }

    fn start(self: Box<Self>, load: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        let UpPlan {
            plan,
            window,
            inner,
            factor,
            ..
        } = *self;
        plan.start(load)
            .map(move |r| {
                r.map(|f| {
                    Box::new(UpFetched {
                        fetched: f,
                        window,
                        inner,
                        factor,
                    }) as Box<dyn Fetched>
                })
            })
            .boxed()
    }
}

struct UpFetched {
    fetched: Box<dyn Fetched>,
    window: Window,
    inner: Window,
    factor: usize,
}

fn replicate<T: Element>(a: &Array3<T>, w: Window, iw: Window, f: usize) -> Result<BlockData> {
    let (bands, ih, iwid) = a.dim();
    if (ih, iwid) != (iw.height, iw.width) {
        return Err(FloRastError::internal(format!(
            "bloque original de {ih}×{iwid}, se esperaba {}×{}",
            iw.height, iw.width
        )));
    }
    let mut out = BlockData::try_filled::<T>(bands, w.height, w.width, T::default())?;
    let mut o = T::view_mut(&mut out).ok_or_else(|| FloRastError::internal("tipo de bloque"))?;
    for b in 0..bands {
        for r in 0..w.height {
            let sr = (w.row + r) / f - iw.row;
            for c in 0..w.width {
                o[[b, r, c]] = a[[b, sr, (w.col + c) / f - iw.col]];
            }
        }
    }
    Ok(out)
}

impl Fetched for UpFetched {
    fn decode(self: Box<Self>, cancel: &CancelToken) -> Result<BlockData> {
        let d = self.fetched.decode(cancel)?;
        cancel.check()?;
        let (w, iw, f) = (self.window, self.inner, self.factor);
        with_block!(&d, a => replicate(a, w, iw, f))
    }
}
