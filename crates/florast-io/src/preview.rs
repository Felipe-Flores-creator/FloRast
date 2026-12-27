// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Imagen para mostrar en pantalla, por teselas (la usa el panel de
//! etiquetado). No sirve para medir: los valores van estirados a 8 bits.
//!
//! La tesela `(z, x, y)` cubre `TILE · 2^z` píxeles del ráster por lado,
//! contados desde la esquina superior izquierda. Se lee de la overview más
//! chica que alcance para ese acercamiento; si el archivo no tiene, de la
//! resolución completa por partes, promediando. Toda la memoria sale del
//! presupuesto del motor.

use std::time::{Duration, Instant};

use florast_core::{
    BlockData, BlockSource, CancelToken, Element, FloRastError, RasterSpec, Reservation, Result,
    SourceCtx, Window, with_block,
};

use crate::read::CogSource;

/// Lado de una tesela de pantalla, en píxeles.
pub const TILE: usize = 256;

/// Mayor lado que se lee de una vez, en píxeles de la fuente.
const MAX_READ: usize = 1024;

/// Cuánto se espera a que otros trabajos liberen memoria.
const MEMORY_WAIT: Duration = Duration::from_secs(30);

/// Un ráster abierto para mostrarlo.
#[derive(Debug, Clone)]
pub struct Preview {
    /// La resolución completa y luego las overviews, de mayor a menor.
    levels: Vec<CogSource>,
    alpha: Option<usize>,
}

/// Acumulado de un píxel de pantalla.
#[derive(Clone, Copy, Default)]
struct Acc {
    sum: [f64; 3],
    n: u32,
}

/// Píxeles de la fuente `[a, b)` que caen en el píxel de pantalla `i`, si
/// cada uno abarca `k` píxeles. Nunca queda vacío.
fn span(i: usize, k: f64, size: usize) -> (usize, usize) {
    let a = ((i as f64 * k) as usize).min(size.saturating_sub(1));
    let b = (((i + 1) as f64 * k) as usize).clamp(a + 1, size.max(a + 1));
    (a, b)
}

async fn reserve(ctx: &SourceCtx<'_>, bytes: u64) -> Result<Reservation> {
    const WHAT: &str = "la vista de la imagen";
    ctx.budget.check_fits(bytes, WHAT)?;
    let start = Instant::now();
    loop {
        if let Some(r) = ctx.budget.try_reserve(bytes) {
            return Ok(r);
        }
        if start.elapsed() > MEMORY_WAIT {
            return Err(FloRastError::OutOfMemory {
                needed: bytes,
                context: format!("{WHAT}: otros trabajos ocupan la memoria del motor"),
            });
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Lee `w` y se lo pasa a `f` con la memoria reservada.
async fn with_window<R>(
    src: &CogSource,
    w: Window,
    ctx: &SourceCtx<'_>,
    cancel: &CancelToken,
    f: impl FnOnce(&BlockData) -> R,
) -> Result<R> {
    cancel.check()?;
    let plan = src.plan(w, ctx)?;
    let cost = plan.cost();
    // Una sola reserva: con dos, varias teselas a la vez podrían quedarse
    // esperándose entre ellas.
    let mut load = reserve(ctx, cost.load + cost.decoded).await?;
    let decoded = load.split(cost.decoded)?;
    let block = plan.start(load).await?.decode(cancel)?;
    let r = f(&block);
    drop(block);
    drop(decoded);
    Ok(r)
}

impl Preview {
    /// Prepara la vista de `src` (no lee la imagen).
    pub fn new(src: CogSource) -> Self {
        let alpha = src.alpha_band();
        let mut levels = src.overviews();
        levels.insert(0, src);
        Self { levels, alpha }
    }

    /// Especificación del ráster a resolución completa.
    pub fn spec(&self) -> &RasterSpec {
        self.levels[0].spec()
    }

    /// Banda alfa (desde 0), si la tiene.
    pub fn alpha_band(&self) -> Option<usize> {
        self.alpha
    }

    /// Número de overviews que se pueden usar.
    pub fn overview_count(&self) -> usize {
        self.levels.len() - 1
    }

    /// Mayor `z` útil: aquel en que el ráster entero cabe en una tesela.
    pub fn max_zoom(&self) -> u32 {
        let side = self.spec().width.max(self.spec().height);
        let mut z = 0;
        while (TILE << z) < side {
            z += 1;
        }
        z
    }

    fn check_bands(&self, bands: &[usize]) -> Result<()> {
        let n = self.spec().bands;
        match bands.iter().find(|&&b| b >= n) {
            Some(b) => Err(FloRastError::InvalidInput(format!(
                "la banda {} no existe: el ráster tiene {n}",
                b + 1
            ))),
            None => Ok(()),
        }
    }

    /// Tesela RGBA (`TILE × TILE × 4` bytes). `bands` son las del rojo, verde
    /// y azul (desde 0) y `range` el valor que se ve negro y el que se ve a
    /// pleno color en cada una. Lo que cae fuera del ráster o no tiene dato
    /// queda transparente.
    pub async fn tile(
        &self,
        (z, x, y): (u32, usize, usize),
        bands: [usize; 3],
        range: [(f64, f64); 3],
        ctx: &SourceCtx<'_>,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>> {
        self.check_bands(&bands)?;
        let (width, height) = (self.spec().width, self.spec().height);
        if z > self.max_zoom() {
            return Err(FloRastError::InvalidInput(format!(
                "acercamiento {z} fuera de rango (máximo {})",
                self.max_zoom()
            )));
        }
        let s = 1usize << z;
        let mut out = vec![0u8; TILE * TILE * 4];
        // Píxeles de pantalla del ráster completo a este acercamiento.
        let (sw, sh) = (width.div_ceil(s), height.div_ceil(s));
        let (Some(px), Some(py)) = (x.checked_mul(TILE), y.checked_mul(TILE)) else {
            return Ok(out);
        };
        if px >= sw || py >= sh {
            return Ok(out);
        }
        let (tw, th) = ((sw - px).min(TILE), (sh - py).min(TILE));
        // La overview más chica que no pierde detalle (con holgura por el
        // redondeo de su tamaño).
        let src = self
            .levels
            .iter()
            .rev()
            .find(|l| width as f64 / l.spec().width as f64 <= s as f64 * 1.01)
            .unwrap_or(&self.levels[0]);
        let (lw, lh) = (src.spec().width, src.spec().height);
        let kx = s as f64 * lw as f64 / width as f64;
        let ky = s as f64 * lh as f64 / height as f64;
        let step = |k: f64| ((MAX_READ as f64 / k) as usize).clamp(1, TILE);
        let (stepx, stepy) = (step(kx), step(ky));
        for r0 in (0..th).step_by(stepy) {
            let r1 = (r0 + stepy).min(th);
            for c0 in (0..tw).step_by(stepx) {
                let c1 = (c0 + stepx).min(tw);
                let cols: Vec<_> = (c0..c1).map(|c| span(px + c, kx, lw)).collect();
                let rows: Vec<_> = (r0..r1).map(|r| span(py + r, ky, lh)).collect();
                let (Some(cf), Some(cl), Some(rf), Some(rl)) =
                    (cols.first(), cols.last(), rows.first(), rows.last())
                else {
                    continue;
                };
                let w = Window::new(cf.0, rf.0, cl.1 - cf.0, rl.1 - rf.0);
                let nodata = src.spec().nodata;
                with_window(src, w, ctx, cancel, |block| {
                    for (r, rs) in (r0..r1).zip(&rows) {
                        for (c, cs) in (c0..c1).zip(&cols) {
                            let acc = self.mean(block, w, *rs, *cs, bands, nodata);
                            if acc.n == 0 {
                                continue;
                            }
                            let at = (r * TILE + c) * 4;
                            for b in 0..3 {
                                let (lo, hi) = range[b];
                                let v = acc.sum[b] / f64::from(acc.n);
                                let d = if hi > lo { (v - lo) / (hi - lo) } else { 0.5 };
                                out[at + b] = (d * 255.0).round().clamp(0.0, 255.0) as u8;
                            }
                            out[at + 3] = 255;
                        }
                    }
                })
                .await?;
            }
        }
        Ok(out)
    }

    /// Promedio de los píxeles con dato en filas `rs` y columnas `cs`.
    fn mean(
        &self,
        block: &BlockData,
        w: Window,
        rs: (usize, usize),
        cs: (usize, usize),
        bands: [usize; 3],
        nodata: Option<f64>,
    ) -> Acc {
        let mut acc = Acc::default();
        with_block!(block, a => {
            for r in rs.0 - w.row..rs.1 - w.row {
                for c in cs.0 - w.col..cs.1 - w.col {
                    if self.alpha.is_some_and(|b| a[[b, r, c]].to_f64() == 0.0) {
                        continue;
                    }
                    let v = bands.map(|b| a[[b, r, c]].to_f64());
                    if !has_data(&v, nodata) {
                        continue;
                    }
                    for (s, x) in acc.sum.iter_mut().zip(v) {
                        *s += x;
                    }
                    acc.n += 1;
                }
            }
        });
        acc
    }

    /// Rango `(percentil 2, percentil 98)` de cada banda, de una muestra
    /// repartida por la imagen. `(0, 1)` si la muestra no tiene datos.
    pub async fn ranges(
        &self,
        ctx: &SourceCtx<'_>,
        cancel: &CancelToken,
    ) -> Result<Vec<(f64, f64)>> {
        const GRID: usize = 5;
        const SIDE: usize = 64;
        // La overview más chica que todavía llena la muestra.
        let src = self
            .levels
            .iter()
            .rev()
            .find(|l| l.spec().width.min(l.spec().height) >= GRID * SIDE)
            .unwrap_or(&self.levels[0]);
        let spec = src.spec();
        let (tw, th) = (spec.width.min(SIDE), spec.height.min(SIDE));
        let mut values: Vec<Vec<f64>> = vec![Vec::new(); spec.bands];
        let mut last = None;
        for i in 0..GRID * GRID {
            let at = |k: usize, free: usize| free * (2 * k + 1) / (2 * GRID);
            let w = Window::new(
                at(i % GRID, spec.width - tw),
                at(i / GRID, spec.height - th),
                tw,
                th,
            );
            if last.replace(w) == Some(w) {
                continue;
            }
            with_window(src, w, ctx, cancel, |block| {
                with_block!(block, a => {
                    for (b, out) in values.iter_mut().enumerate() {
                        for r in 0..th {
                            for c in 0..tw {
                                let v = a[[b, r, c]].to_f64();
                                let seen = self.alpha.is_none_or(|k| a[[k, r, c]].to_f64() != 0.0);
                                if seen && has_data(&[v], spec.nodata) {
                                    out.push(v);
                                }
                            }
                        }
                    }
                });
            })
            .await?;
        }
        Ok(values
            .into_iter()
            .map(|mut v| {
                v.sort_unstable_by(f64::total_cmp);
                let at = |p: usize| v.get((v.len().saturating_sub(1)) * p / 100).copied();
                match (at(2), at(98)) {
                    (Some(a), Some(b)) => (a, b),
                    _ => (0.0, 1.0),
                }
            })
            .collect())
    }
}

/// `false` si algún valor no es finito o si todos son el valor sin dato (en
/// fotos de 8 bits suele ser 255, que en una sola banda es un color normal).
fn has_data(v: &[f64], nodata: Option<f64>) -> bool {
    v.iter().all(|x| x.is_finite()) && !v.iter().all(|&x| nodata == Some(x))
}
