// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Pila de fuentes leída por etapas.
//!
//! [`Stack`] presenta N fuentes de la misma grilla como una sola, con las
//! bandas de todas en orden. Sirve para reducciones temporales (mediana de
//! 30 escenas): leer los 30 miembros a la vez exige la memoria de todas sus
//! teselas completas (~15 MiB por escena y banda en Sentinel-2 con bloques de
//! 512², `docs/BENCHMARKS.md`, Fase 3). Aquí los miembros se cargan y
//! decodifican **uno a uno** y de cada uno solo se conserva el recorte del
//! bloque. La memoria del bloque es
//!
//! `máx(carga de un miembro) + máx(decodificado de un miembro) + Σ recortes`
//!
//! en lugar de `Σ cargas + Σ decodificados`.
//!
//! El coordinador planifica los miembros solo para calcular el costo. Cada
//! miembro se vuelve a planificar justo antes de cargarlo, para compartir
//! las cargas en vuelo de otros bloques (con planes hechos en el coordinador
//! y arrancados mucho después, dos bloques leían la misma tesela dos veces).
//! La carga de cada miembro recibe una parte de la reserva del bloque, que
//! se repone antes del miembro siguiente si hace falta (la carga anterior
//! dejó teselas en la caché, con su propia reserva). La reposición espera
//! memoria (pidiendo a la caché que libere) con espera creciente y atenta a
//! la cancelación.

use std::sync::Arc;
use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;

use crate::block::BlockData;
use crate::cache::TileCache;
use crate::cancel::CancelToken;
use crate::compute::ComputePool;
use crate::dtype::Element;
use crate::engine::{BlockSource, Fetched, ReadCost, ReadPlan, SourceCtx};
use crate::error::{FloRastError, Result};
use crate::grid::Window;
use crate::memory::{MemoryBudget, Reservation};
use crate::spec::RasterSpec;
use crate::with_block;

/// Fuentes de la misma grilla, tipo y nodata, apiladas por bandas y leídas
/// una a una por bloque.
pub struct Stack {
    members: Vec<Arc<dyn BlockSource>>,
    spec: RasterSpec,
}

impl std::fmt::Debug for Stack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Stack({} miembros, {} bandas)",
            self.members.len(),
            self.spec.bands
        )
    }
}

fn same_nodata(a: Option<f64>, b: Option<f64>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x == y || (x.is_nan() && y.is_nan()),
        (None, None) => true,
        _ => false,
    }
}

impl Stack {
    /// Apila `members` (no vacío). Banda `k` del miembro `i` es la banda
    /// `Σ_{j<i} bandas_j + k` de la pila.
    pub fn new(members: Vec<Arc<dyn BlockSource>>) -> Result<Self> {
        let first = members
            .first()
            .ok_or_else(|| FloRastError::InvalidInput("pila sin miembros".into()))?;
        let mut spec = first.spec().clone();
        for (i, m) in members.iter().enumerate().skip(1) {
            let s = m.spec();
            if !s.same_grid(&spec) || s.dtype != spec.dtype || !same_nodata(s.nodata, spec.nodata) {
                return Err(FloRastError::InvalidInput(format!(
                    "el miembro {i} de la pila no coincide con el primero en grilla, tipo o nodata \
                     (reproyecte a una grilla común con florast-warp)"
                )));
            }
            spec.bands += s.bands;
            spec.scale_offset.extend_from_slice(&s.scale_offset);
        }
        Ok(Self { members, spec })
    }

    /// Bandas en que empieza cada miembro.
    pub fn offsets(&self) -> Vec<usize> {
        let mut o = 0;
        self.members
            .iter()
            .map(|m| {
                let r = o;
                o += m.spec().bands;
                r
            })
            .collect()
    }

    /// Número de miembros.
    pub fn len(&self) -> usize {
        self.members.len()
    }

    /// `true` si no tiene miembros (nunca: `new` lo rechaza).
    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }
}

impl BlockSource for Stack {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }

    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        sequential_plan(
            &self.members,
            &self.spec,
            window,
            ctx,
            Arc::new(Bands(self.offsets())),
        )
    }
}

/// Cómo se combinan los bloques de miembros leídos uno a uno
/// ([`sequential_plan`]).
pub trait Combine: Send + Sync {
    /// Bloque inicial (`spec` es la de la fuente combinada).
    fn init(&self, spec: &RasterSpec, window: Window) -> Result<BlockData>;
    /// Agrega el bloque del miembro `member` (en orden).
    fn add(&self, acc: &mut BlockData, member: usize, block: &BlockData) -> Result<()>;
}

/// Pila: el miembro `i` ocupa las bandas desde `offsets[i]`.
struct Bands(Vec<usize>);

impl Combine for Bands {
    fn init(&self, spec: &RasterSpec, window: Window) -> Result<BlockData> {
        fill_block(spec, window, spec.nodata.unwrap_or(f64::NAN))
    }
    fn add(&self, acc: &mut BlockData, member: usize, block: &BlockData) -> Result<()> {
        let at = *self
            .0
            .get(member)
            .ok_or_else(|| FloRastError::internal("miembro fuera de la pila"))?;
        copy_into(acc, block, at, block.dim().0)
    }
}

/// Plan que lee `members` (de la grilla de `spec`) **uno a uno** y combina
/// sus bloques con `combine`. Memoria del bloque:
/// `máx(carga) + máx(decodificado) + salida`, en lugar de sumas.
///
/// El coordinador planifica los miembros solo para calcular el costo; cada
/// miembro se vuelve a planificar justo antes de cargarlo (ver el
/// encabezado del módulo).
pub fn sequential_plan(
    members: &[Arc<dyn BlockSource>],
    spec: &RasterSpec,
    window: Window,
    ctx: &SourceCtx<'_>,
    combine: Arc<dyn Combine>,
) -> Result<Box<dyn ReadPlan>> {
    let (mut load, mut decoded) = (0, 0);
    for m in members {
        let c = m.plan(window, ctx)?.cost();
        load = load.max(c.load);
        decoded = decoded.max(c.decoded);
    }
    let out = (window.pixels() * spec.dtype.size_bytes() * spec.bands) as u64;
    Ok(Box::new(SeqPlan {
        members: members.to_vec(),
        window,
        spec: spec.clone(),
        cost: ReadCost {
            load,
            decoded: decoded + out,
        },
        combine,
        cache: Arc::clone(ctx.cache),
        compute: ctx.compute.clone(),
        budget: Arc::clone(ctx.budget),
    }))
}

struct SeqPlan {
    members: Vec<Arc<dyn BlockSource>>,
    window: Window,
    spec: RasterSpec,
    cost: ReadCost,
    combine: Arc<dyn Combine>,
    cache: Arc<TileCache>,
    compute: ComputePool,
    budget: Arc<MemoryBudget>,
}

impl ReadPlan for SeqPlan {
    fn cost(&self) -> ReadCost {
        self.cost
    }

    fn start(self: Box<Self>, load: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        run(*self, load).boxed()
    }
}

/// Cancela el token al soltarse: si el motor abandona la lectura (cancelación
/// o error en otro bloque), las decodificaciones pendientes en el pool lo ven.
struct CancelOnDrop(CancelToken);
impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Espera máxima para reponer la reserva de carga entre miembros.
const RESERVE_DEADLINE: Duration = Duration::from_secs(30);

/// Espera hasta reservar `bytes` (pidiendo a la caché que libere). Es la
/// única espera de memoria dentro de tokio: asíncrona, atenta a la
/// cancelación y acotada; si en [`RESERVE_DEADLINE`] no hay memoria (otros
/// bloques la retienen mientras esperan a su vez), falla con un error claro
/// en lugar de colgarse.
async fn reserve(
    budget: &Arc<MemoryBudget>,
    bytes: u64,
    cancel: &CancelToken,
) -> Result<Reservation> {
    let start = std::time::Instant::now();
    let mut wait = Duration::from_millis(2);
    loop {
        if let Some(r) = budget.try_reserve(bytes) {
            return Ok(r);
        }
        cancel.check()?;
        if start.elapsed() > RESERVE_DEADLINE {
            return Err(FloRastError::OutOfMemory {
                needed: bytes,
                context: format!(
                    "no se obtuvo memoria para la carga siguiente de una lectura secuencial \
                     en {} s (presupuesto {:.1} MiB, en uso {:.1} MiB). Aumente el límite de \
                     memoria o reduzca el tamaño de bloque",
                    RESERVE_DEADLINE.as_secs(),
                    budget.limit() as f64 / 1048576.0,
                    budget.used() as f64 / 1048576.0
                ),
            });
        }
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(Duration::from_millis(100));
    }
}

async fn run(p: SeqPlan, mut slot: Reservation) -> Result<Box<dyn Fetched>> {
    let SeqPlan {
        members,
        window,
        spec,
        combine,
        cache,
        compute,
        budget,
        ..
    } = p;
    let guard = CancelOnDrop(CancelToken::new());
    let cancel = guard.0.clone();
    let mut out = Some(combine.init(&spec, window)?);
    for (i, m) in members.into_iter().enumerate() {
        cancel.check()?;
        let plan = m.plan(
            window,
            &SourceCtx {
                cache: &cache,
                compute: &compute,
                budget: &budget,
            },
        )?;
        let need = plan.cost().load;
        // Repone la reserva de carga: lo que la carga anterior dejó en caché
        // (con su propia reserva) o lo que la caché soltó desde el plan.
        if slot.bytes() < need {
            let extra = reserve(&budget, need - slot.bytes(), &cancel).await?;
            slot = merge(slot, extra)?;
        }
        let load = slot.split(need)?;
        let fetched = plan.start(load).await?;
        let mut acc = out
            .take()
            .ok_or_else(|| FloRastError::internal("lectura secuencial sin bloque de salida"))?;
        let c = cancel.clone();
        let comb = Arc::clone(&combine);
        acc = compute
            .run(move || {
                let b = fetched.decode(&c)?;
                comb.add(&mut acc, i, &b)?;
                Ok(acc)
            })
            .await?;
        out = Some(acc);
    }
    drop(slot);
    let data =
        out.ok_or_else(|| FloRastError::internal("lectura secuencial sin bloque de salida"))?;
    // El guardia se suelta aquí sin efecto (ya no hay decodificaciones).
    drop(guard);
    Ok(Box::new(Ready(data)))
}

/// Une dos reservas del mismo presupuesto.
fn merge(mut a: Reservation, b: Reservation) -> Result<Reservation> {
    a.absorb(b)?;
    Ok(a)
}

/// Bloque de `spec` (bandas y tipo) lleno con `fill`.
pub fn fill_block(spec: &RasterSpec, w: Window, fill: f64) -> Result<BlockData> {
    fn f<T: Element>(b: usize, w: Window, v: f64) -> Result<BlockData> {
        BlockData::try_filled::<T>(b, w.height, w.width, T::from_f64(v))
    }
    use crate::dtype::DType::*;
    match spec.dtype {
        U8 => f::<u8>(spec.bands, w, fill),
        U16 => f::<u16>(spec.bands, w, fill),
        I16 => f::<i16>(spec.bands, w, fill),
        U32 => f::<u32>(spec.bands, w, fill),
        I32 => f::<i32>(spec.bands, w, fill),
        F32 => f::<f32>(spec.bands, w, fill),
        F64 => f::<f64>(spec.bands, w, fill),
    }
}

fn copy_into(dst: &mut BlockData, src: &BlockData, at: usize, n: usize) -> Result<()> {
    fn go<T: Element>(
        d: &mut ndarray::Array3<T>,
        src: &BlockData,
        at: usize,
        n: usize,
    ) -> Result<()> {
        let s = T::view(src).ok_or_else(|| FloRastError::internal("tipo distinto en la pila"))?;
        let (sb, sh, sw) = s.dim();
        let (_, dh, dw) = d.dim();
        if sb != n || (sh, sw) != (dh, dw) {
            return Err(FloRastError::internal(format!(
                "miembro de la pila con forma {:?}; se esperaba ({n}, {dh}, {dw})",
                s.dim()
            )));
        }
        for k in 0..n {
            d.index_axis_mut(ndarray::Axis(0), at + k)
                .assign(&s.index_axis(ndarray::Axis(0), k));
        }
        Ok(())
    }
    with_block!(dst, a => go(a, src, at, n))
}

struct Ready(BlockData);
impl Fetched for Ready {
    fn decode(self: Box<Self>, _c: &CancelToken) -> Result<BlockData> {
        Ok(self.0)
    }
}
