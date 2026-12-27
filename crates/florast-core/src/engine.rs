// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Motor de ejecución por bloques.
//!
//! Modelo de hilos (ver `docs/DESIGN.md` §5.4):
//!
//! - el llamador recibe un [`JobHandle`] de inmediato y nunca hace trabajo;
//! - un hilo coordinador por trabajo despacha bloques y escribe en orden;
//! - un runtime tokio pequeño hace solo E/S (`BlockSource::fetch`);
//! - un pool rayon propio (por defecto `núcleos − 1` hilos) decodifica,
//!   calcula y codifica.
//!
//! Memoria (ver `docs/DESIGN.md` §6): antes de lanzar un bloque, el
//! coordinador calcula su costo (lectura, decodificación, cálculo y
//! codificación) y reserva esa cantidad en el [`MemoryBudget`] del motor. Si
//! no cabe, espera a que otros bloques terminen: eso es el backpressure. Los
//! bloques se lanzan en orden, así que el siguiente a escribir siempre tiene
//! su reserva y no hay bloqueo mutuo.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use futures::FutureExt;
use futures::future::{BoxFuture, try_join_all};

use crate::block::{Block, BlockData};
use crate::cache::TileCache;
use crate::cancel::CancelToken;
use crate::compute::ComputePool;
use crate::error::{FloRastError, Result};
use crate::grid::{ChunkGrid, Window};
use crate::memory::{MemoryBudget, MemoryLimit, Reservation};
use crate::panic::{catch, panic_message};
use crate::progress::{Progress, ProgressFn, ProgressTracker};
use crate::spec::RasterSpec;

/// Datos de un bloque ya leídos (p. ej. bytes comprimidos), pendientes de decodificar.
pub trait Fetched: Send {
    /// Decodifica en un hilo de cómputo.
    fn decode(self: Box<Self>, cancel: &CancelToken) -> Result<BlockData>;
}

/// Memoria que necesita leer un bloque de una fuente (bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReadCost {
    /// Memoria de las cargas que inicia este plan (bytes leídos, buffers de
    /// descompresión y teselas resultantes). Se entrega al plan en
    /// [`ReadPlan::start`]; parte puede sobrevivir al bloque (teselas
    /// compartidas o en caché), con su propia reserva.
    pub load: u64,
    /// Tamaño del bloque decodificado que entrega [`Fetched::decode`].
    pub decoded: u64,
}

/// Lectura planificada de un bloque. Se crea en el hilo coordinador (barato,
/// sin E/S) para conocer su costo antes de reservar memoria.
pub trait ReadPlan: Send {
    /// Costo de memoria de la lectura.
    fn cost(&self) -> ReadCost;
    /// Inicia la lectura con `load` (exactamente `cost().load` bytes
    /// reservados). El futuro corre en el runtime de E/S: el cálculo pesado
    /// (descompresión) va al pool con [`ComputePool::run`].
    fn start(self: Box<Self>, load: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>>;
}

/// Recursos del motor disponibles para las fuentes al planificar.
#[derive(Debug, Clone, Copy)]
pub struct SourceCtx<'a> {
    /// Caché de teselas del motor.
    pub cache: &'a Arc<TileCache>,
    /// Pool de cómputo del motor.
    pub compute: &'a ComputePool,
    /// Presupuesto de memoria del motor (para fuentes que reservan por
    /// etapas, como [`crate::Stack`]).
    pub budget: &'a Arc<MemoryBudget>,
}

/// Fuente de bloques.
pub trait BlockSource: Send + Sync {
    /// Especificación del ráster.
    fn spec(&self) -> &RasterSpec;
    /// Planifica la lectura de `window` (sin E/S).
    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>>;
    /// `false` solo si es seguro que la fuente no tiene ningún dato en
    /// `window`. Permite que un mosaico de cientos de fuentes no planifique
    /// ni recorra las que no tocan el bloque.
    fn may_touch(&self, _window: Window) -> bool {
        true
    }
}

/// Codificador de bloques de salida (corre en el pool de cómputo).
pub trait BlockEncoder: Send + Sync {
    /// Codifica un bloque.
    fn encode(&self, block: &Block, cancel: &CancelToken) -> Result<Vec<u8>>;
    /// Cota superior de la memoria que usa `encode` para un bloque de
    /// `window` (buffers temporales y salida), sin contar el bloque de entrada.
    fn cost(&self, window: Window) -> u64;
}

/// Destino de bloques. Recibe los bloques en orden fila-mayor.
///
/// Si se descarta sin llamar a [`BlockSink::commit`], debe eliminar cualquier
/// salida parcial.
pub trait BlockSink: Send {
    /// Especificación de la salida.
    fn spec(&self) -> &RasterSpec;
    /// Grilla de bloques de la salida.
    fn grid(&self) -> ChunkGrid;
    /// Codificador asociado.
    fn encoder(&self) -> Arc<dyn BlockEncoder>;
    /// Escribe el bloque `index` ya codificado.
    fn write(&mut self, index: usize, encoded: Vec<u8>) -> Result<()>;
    /// Finaliza la salida de forma atómica y devuelve su ruta.
    fn commit(self: Box<Self>) -> Result<PathBuf>;
}

/// Contexto de un bloque para la función de mapeo.
#[derive(Debug, Clone, Copy)]
pub struct BlockCtx<'a> {
    /// Ventana del bloque de salida. Con halo, los bloques de entrada cubren
    /// una ventana mayor (su propio campo `window`), recortada al ráster.
    pub window: Window,
    /// Token de cancelación: los kernels largos deben consultarlo periódicamente.
    pub cancel: &'a CancelToken,
}

/// Función que calcula un bloque de salida a partir de los bloques de entrada.
pub type MapFn = Arc<dyn Fn(&[Block], &BlockCtx<'_>) -> Result<BlockData> + Send + Sync>;

/// Memoria temporal (bytes) que usa la función de mapeo para un bloque de
/// salida, además de su salida y de los bloques de entrada.
pub type ScratchFn = Arc<dyn Fn(Window) -> u64 + Send + Sync>;

/// Trabajo de mapeo por bloques: `salida = f(entradas)` sobre la misma grilla.
pub struct MapJob {
    inputs: Vec<Arc<dyn BlockSource>>,
    map: MapFn,
    sink: Box<dyn BlockSink>,
    scratch: ScratchFn,
    halo: usize,
}

impl MapJob {
    /// Crea el trabajo. Valida, antes de leer nada, que todas las entradas
    /// estén en la misma grilla que la salida.
    pub fn new(
        inputs: Vec<Arc<dyn BlockSource>>,
        map: MapFn,
        sink: Box<dyn BlockSink>,
    ) -> Result<Self> {
        let out = sink.spec();
        out.validate()?;
        for (i, s) in inputs.iter().enumerate() {
            let spec = s.spec();
            spec.validate()?;
            if !spec.same_grid(out) {
                return Err(FloRastError::InvalidInput(format!(
                    "la entrada {i} ({}×{}, {:?}) no está en la grilla de salida ({}×{}, {:?}); \
                     la reproyección llega en la Fase 4",
                    spec.width, spec.height, spec.crs, out.width, out.height, out.crs
                )));
            }
        }
        // Por defecto se supone que la función copia cada banda de entrada a
        // `f64` (8 bytes por banda y píxel), el patrón más común.
        let per_pixel = 8 * inputs.iter().map(|s| s.spec().bands as u64).sum::<u64>();
        Ok(Self {
            inputs,
            map,
            sink,
            scratch: Arc::new(move |w: Window| w.pixels() as u64 * per_pixel),
            halo: 0,
        })
    }

    /// Trabajo que escribe `source` tal cual en `sink` (mismo tipo y bandas).
    pub fn copy(source: Arc<dyn BlockSource>, sink: Box<dyn BlockSink>) -> Result<Self> {
        let map: MapFn = Arc::new(|b, _| {
            b.first()
                .map(|b| b.data.clone())
                .ok_or_else(|| FloRastError::internal("copia sin entrada"))
        });
        Ok(Self::new(vec![source], map, sink)?.with_scratch_per_pixel(0))
    }

    /// Declara la memoria temporal que usa la función de mapeo por píxel del
    /// bloque, además de su salida (por defecto, 8 bytes por banda de entrada).
    pub fn with_scratch_per_pixel(mut self, bytes: u64) -> Self {
        self.scratch = Arc::new(move |w: Window| w.pixels() as u64 * bytes);
        self
    }

    /// Declara la memoria temporal de la función como función de la ventana
    /// del bloque de salida.
    pub fn with_scratch(mut self, f: ScratchFn) -> Self {
        self.scratch = f;
        self
    }

    /// Lee las entradas con `halo` píxeles más por lado (recortado al
    /// ráster), para operaciones focales. La función recibe bloques de
    /// entrada mayores que el de salida.
    pub fn with_halo(mut self, halo: usize) -> Self {
        self.halo = halo;
        self
    }
}

/// Opciones del motor.
#[derive(Debug, Clone)]
pub struct EngineOptions {
    /// Hilos de cómputo; `None` = `núcleos − 1` (mínimo 1).
    pub compute_threads: Option<usize>,
    /// Hilos de E/S de tokio.
    pub io_threads: usize,
    /// Bloques en vuelo como máximo; `None` = `max(4, 2 · hilos de cómputo)`.
    pub max_in_flight: Option<usize>,
    /// Intervalo mínimo entre llamadas al callback de progreso.
    pub progress_interval: Duration,
    /// Límite de memoria del motor (compartido por sus trabajos).
    pub memory: MemoryLimit,
    /// Fracción del límite que puede ocupar la caché de teselas (0 la desactiva).
    pub cache_fraction: f64,
    /// Despachar los bloques por franjas de dos filas (por defecto) en vez de
    /// fila por fila, para que la caché reutilice las teselas de origen que
    /// comparten bloques vecinos. Ver `strip_row_wait`.
    pub strip_order: bool,
}

impl Default for EngineOptions {
    fn default() -> Self {
        Self {
            compute_threads: None,
            io_threads: 2,
            max_in_flight: None,
            progress_interval: Duration::from_millis(100),
            memory: MemoryLimit::Auto,
            cache_fraction: 0.25,
            strip_order: true,
        }
    }
}

/// `núcleos lógicos − 1` (mínimo 1), para dejar CPU a la interfaz.
pub fn default_compute_threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get().saturating_sub(1).max(1))
        .unwrap_or(1)
}

/// Opciones de una ejecución.
#[derive(Clone, Default)]
pub struct RunOptions {
    /// Token de cancelación.
    pub cancel: CancelToken,
    /// Callback de progreso (opcional).
    pub progress: Option<ProgressFn>,
}

/// Tiempo acumulado por etapa (suma sobre todos los hilos).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StageTimes {
    /// Desde que el bloque se lanza hasta que tiene todos sus datos leídos
    /// (E/S y descompresión de teselas, incluida la espera de teselas
    /// compartidas).
    pub read: Duration,
    /// Copia de teselas a bloques de entrada.
    pub decode: Duration,
    /// Función de mapeo.
    pub map: Duration,
    /// Codificación de la salida.
    pub encode: Duration,
    /// Escritura (hilo coordinador).
    pub write: Duration,
    /// Tiempo del coordinador esperando memoria con bloques pendientes de lanzar.
    pub memory_wait: Duration,
}

#[derive(Default)]
struct StageCounters {
    read: AtomicU64,
    decode: AtomicU64,
    map: AtomicU64,
    encode: AtomicU64,
}

impl StageCounters {
    fn add(c: &AtomicU64, since: Instant) {
        c.fetch_add(since.elapsed().as_nanos() as u64, Ordering::Relaxed);
    }
    fn get(c: &AtomicU64) -> Duration {
        Duration::from_nanos(c.load(Ordering::Relaxed))
    }
}

/// Resultado de un trabajo terminado.
#[derive(Debug, Clone, PartialEq)]
pub struct JobOutput {
    /// Ruta final de la salida.
    pub path: PathBuf,
    /// Bloques escritos.
    pub blocks: usize,
    /// Duración total.
    pub elapsed: Duration,
    /// Tiempo por etapa.
    pub stages: StageTimes,
}

/// Apaga el runtime sin bloquear cuando se suelta la última referencia.
struct RuntimeHolder(Option<tokio::runtime::Runtime>);

impl Drop for RuntimeHolder {
    fn drop(&mut self) {
        if let Some(rt) = self.0.take() {
            rt.shutdown_background();
        }
    }
}

/// Motor de ejecución: posee el pool de cómputo y el runtime de E/S.
pub struct Engine {
    pool: Arc<rayon::ThreadPool>,
    runtime: Arc<RuntimeHolder>,
    io: tokio::runtime::Handle,
    compute_threads: usize,
    budget: Arc<MemoryBudget>,
    cache: Arc<TileCache>,
    compute: ComputePool,
    opts: EngineOptions,
}

impl Engine {
    /// Crea un motor.
    pub fn new(opts: EngineOptions) -> Result<Self> {
        let compute_threads = opts
            .compute_threads
            .unwrap_or_else(default_compute_threads)
            .max(1);
        let budget = MemoryBudget::from_limit(opts.memory)?;
        let fraction = if opts.cache_fraction.is_finite() {
            opts.cache_fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let cache = TileCache::new(&budget, (budget.limit() as f64 * fraction) as u64);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(compute_threads)
            .thread_name(|i| format!("florast-compute-{i}"))
            .build()
            .map_err(|e| {
                FloRastError::internal(format!("no se pudo crear el pool de cómputo: {e}"))
            })?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(opts.io_threads.max(1))
            // Lecturas locales de `object_store` usan `spawn_blocking`: se
            // acotan (por defecto tokio permite 512 hilos).
            .max_blocking_threads(32)
            .thread_name("florast-io")
            .enable_all()
            .build()
            .map_err(|e| {
                FloRastError::internal(format!("no se pudo crear el runtime de E/S: {e}"))
            })?;
        let io = runtime.handle().clone();
        let pool = Arc::new(pool);
        Ok(Self {
            compute: ComputePool::new(Arc::clone(&pool)),
            pool,
            runtime: Arc::new(RuntimeHolder(Some(runtime))),
            io,
            compute_threads,
            budget,
            cache,
            opts,
        })
    }

    /// Presupuesto de memoria del motor.
    pub fn memory_budget(&self) -> &Arc<MemoryBudget> {
        &self.budget
    }

    /// Caché de teselas del motor.
    pub fn tile_cache(&self) -> &Arc<TileCache> {
        &self.cache
    }

    /// Pool de cómputo del motor.
    pub fn compute(&self) -> &ComputePool {
        &self.compute
    }

    /// Hilos de cómputo en uso.
    pub fn compute_threads(&self) -> usize {
        self.compute_threads
    }

    /// Handle del runtime de E/S (para abrir fuentes de forma asíncrona).
    pub fn io_handle(&self) -> &tokio::runtime::Handle {
        &self.io
    }

    /// Lanza un trabajo en segundo plano y vuelve de inmediato.
    pub fn spawn(&self, job: MapJob, run: RunOptions) -> Result<JobHandle> {
        self.spawn_prepared(Box::new(move |_| Ok(job)), run)
    }

    /// Lanza en segundo plano un trabajo que primero se prepara (búsqueda,
    /// apertura de fuentes, armado del grafo) y vuelve de inmediato. La
    /// preparación corre en el hilo del trabajo, no en el del llamador: puede
    /// cancelarse y publica su etapa en el progreso.
    pub fn spawn_prepared(&self, prepare: PrepareFn, run: RunOptions) -> Result<JobHandle> {
        let shared_progress = Arc::new(Mutex::new(Progress::default()));
        let slot = Arc::new((Mutex::new(Slot::Running), Condvar::new()));
        let ctx = JobContext {
            pool: Arc::clone(&self.pool),
            _runtime: Arc::clone(&self.runtime),
            io: self.io.clone(),
            cancel: run.cancel.clone(),
            budget: Arc::clone(&self.budget),
            cache: Arc::clone(&self.cache),
            compute: self.compute.clone(),
            max_in_flight: self
                .opts
                .max_in_flight
                .unwrap_or_else(|| (2 * self.compute_threads).max(4))
                .max(1),
            strip_order: self.opts.strip_order,
            tracker: ProgressTracker::new(
                self.opts.progress_interval,
                run.progress,
                Arc::clone(&shared_progress),
            ),
        };
        let slot_thread = Arc::clone(&slot);
        std::thread::Builder::new()
            .name("florast-job".into())
            .spawn(move || {
                let start = Instant::now();
                let result = catch(|| {
                    let mut ctx = ctx;
                    let mut p = Prepare {
                        cancel: ctx.cancel.clone(),
                        io: ctx.io.clone(),
                        budget: Arc::clone(&ctx.budget),
                        tracker: &mut ctx.tracker,
                    };
                    let job = match prepare(&mut p).and_then(|j| p.cancel.check().map(|()| j)) {
                        Ok(j) => j,
                        Err(e) => {
                            let stage = if e.is_cancelled() {
                                "cancelado"
                            } else {
                                "error"
                            };
                            ctx.tracker.update(stage, 0, 0, true);
                            return Err(e);
                        }
                    };
                    run_job(job, ctx, start)
                });
                let (lock, cv) = &*slot_thread;
                if let Ok(mut s) = lock.lock() {
                    *s = Slot::Done(result);
                }
                cv.notify_all();
            })
            .map_err(|e| {
                FloRastError::internal(format!("no se pudo crear el hilo del trabajo: {e}"))
            })?;
        Ok(JobHandle {
            cancel: run.cancel,
            progress: shared_progress,
            slot,
        })
    }

    /// Ejecuta un trabajo y espera el resultado (bloquea el hilo actual: no
    /// usar desde un hilo de interfaz).
    pub fn run(&self, job: MapJob, run: RunOptions) -> Result<JobOutput> {
        self.spawn(job, run)?.wait()
    }
}

/// Preparación de un trabajo: recibe el contexto y devuelve el trabajo armado.
pub type PrepareFn = Box<dyn FnOnce(&mut Prepare<'_>) -> Result<MapJob> + Send>;

/// Contexto de la preparación de un trabajo ([`Engine::spawn_prepared`]).
pub struct Prepare<'a> {
    cancel: CancelToken,
    io: tokio::runtime::Handle,
    budget: Arc<MemoryBudget>,
    tracker: &'a mut ProgressTracker,
}

impl Prepare<'_> {
    /// Publica la etapa actual en el progreso (p. ej. "búsqueda STAC").
    pub fn stage(&mut self, name: &str) {
        self.tracker.update(name, 0, 0, true);
    }

    /// Publica el avance dentro de una etapa larga de la preparación (p. ej.
    /// puntos leídos). La frecuencia del callback la limita el motor.
    pub fn progress(&mut self, name: &str, done: usize, total: usize) {
        self.tracker.update(name, done, total, false);
    }

    /// Token de cancelación del trabajo.
    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    /// Handle del runtime de E/S.
    pub fn io_handle(&self) -> &tokio::runtime::Handle {
        &self.io
    }

    /// Presupuesto de memoria del motor. Lo que la preparación deje en
    /// memoria durante todo el trabajo (p. ej. geometrías vectoriales) debe
    /// reservarse aquí y la reserva vivir tanto como el trabajo.
    pub fn memory_budget(&self) -> &Arc<MemoryBudget> {
        &self.budget
    }

    /// Ejecuta una tarea de E/S en el runtime y espera su resultado; vuelve
    /// con [`FloRastError::Cancelled`] apenas se cancela el trabajo (la
    /// tarea en curso se abandona y sus lecturas se abortan).
    pub fn block_on<T>(
        &self,
        fut: impl std::future::Future<Output = Result<T>> + Send,
    ) -> Result<T> {
        self.cancel.check()?;
        let cancel = self.cancel.clone();
        self.io.block_on(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => Err(FloRastError::Cancelled),
                r = fut => r,
            }
        })
    }
}

enum Slot {
    Running,
    Done(Result<JobOutput>),
    Taken,
}

/// Referencia a un trabajo en curso. Soltarla sin esperar cancela el trabajo.
pub struct JobHandle {
    cancel: CancelToken,
    progress: Arc<Mutex<Progress>>,
    slot: Arc<(Mutex<Slot>, Condvar)>,
}

impl JobHandle {
    /// Solicita la cancelación (no bloquea).
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Último progreso conocido (no bloquea).
    pub fn progress(&self) -> Progress {
        self.progress.lock().map(|p| p.clone()).unwrap_or_default()
    }

    /// `true` si el trabajo terminó (con éxito, error o cancelación).
    pub fn is_finished(&self) -> bool {
        self.slot
            .0
            .lock()
            .map(|s| !matches!(*s, Slot::Running))
            .unwrap_or(true)
    }

    /// Espera como máximo `timeout`. Devuelve `Some(resultado)` la primera vez
    /// que el trabajo está terminado.
    pub fn wait_timeout(&self, timeout: Duration) -> Option<Result<JobOutput>> {
        let (lock, cv) = &*self.slot;
        let guard = match lock.lock() {
            Ok(g) => g,
            Err(_) => return Some(Err(FloRastError::internal("estado del trabajo envenenado"))),
        };
        let (mut guard, _) = match cv
            .wait_timeout_while(guard, timeout, |s| matches!(s, Slot::Running))
        {
            Ok(v) => v,
            Err(_) => return Some(Err(FloRastError::internal("estado del trabajo envenenado"))),
        };
        match std::mem::replace(&mut *guard, Slot::Taken) {
            Slot::Running => {
                *guard = Slot::Running;
                None
            }
            Slot::Done(r) => Some(r),
            Slot::Taken => Some(Err(FloRastError::InvalidInput(
                "el resultado de este trabajo ya fue entregado".into(),
            ))),
        }
    }

    /// Espera el resultado (bloquea).
    pub fn wait(self) -> Result<JobOutput> {
        loop {
            if let Some(r) = self.wait_timeout(Duration::from_millis(200)) {
                return r;
            }
        }
    }
}

impl Drop for JobHandle {
    fn drop(&mut self) {
        if !self.is_finished() {
            self.cancel.cancel();
        }
    }
}

struct JobContext {
    pool: Arc<rayon::ThreadPool>,
    /// Mantiene vivo el runtime mientras dure el trabajo.
    _runtime: Arc<RuntimeHolder>,
    io: tokio::runtime::Handle,
    cancel: CancelToken,
    budget: Arc<MemoryBudget>,
    cache: Arc<TileCache>,
    compute: ComputePool,
    max_in_flight: usize,
    strip_order: bool,
    tracker: ProgressTracker,
}

/// Bloque planificado a la espera de memoria: (ventana, planes, costo).
type Staged = (Window, Vec<Box<dyn ReadPlan>>, u64);

/// Bloque codificado con la reserva que cubre su memoria hasta escribirse.
type Encoded = (Vec<u8>, Reservation);
type BlockResult = (usize, Result<Encoded>);

/// Memoria de un bloque de trabajo: las cargas que inicia, más el máximo
/// entre sus dos etapas propias:
///
/// - cálculo: bloques decodificados + memoria temporal de la función + salida;
/// - codificación: salida + buffers del codificador.
///
/// (Los bloques decodificados se crean copiando de teselas cuya memoria ya
/// cubren sus propias reservas.)
fn block_cost(reads: &[ReadCost], out_bytes: u64, scratch: u64, encode: u64) -> (u64, u64) {
    let load: u64 = reads.iter().map(|c| c.load).sum();
    let decoded: u64 = reads.iter().map(|c| c.decoded).sum();
    let compute = decoded + scratch + out_bytes;
    let code = out_bytes + encode;
    (load, load + compute.max(code))
}

/// `window` ampliada `halo` píxeles por lado, recortada al ráster.
fn expand(window: Window, halo: usize, spec: &RasterSpec) -> Window {
    if halo == 0 {
        return window;
    }
    let c0 = window.col.saturating_sub(halo);
    let r0 = window.row.saturating_sub(halo);
    let c1 = (window.col + window.width + halo).min(spec.width);
    let r1 = (window.row + window.height + halo).min(spec.height);
    Window::new(c0, r0, c1 - c0, r1 - r0)
}

/// Filas de bloques por franja en el orden de despacho. Dos filas de bloques
/// de 512 cubren una tesela de 1024 (la de Sentinel-2 y la habitual en COG).
const STRIP_ROWS: usize = 2;

/// Memoria que pueden retener los bloques terminados que esperan su turno
/// de escritura en el orden por franjas: una fila de bloques codificados.
///
/// Los bloques se **escriben** siempre en orden fila-mayor. Se **despachan**
/// por franjas ([`ChunkGrid::strip_order`]) para que los bloques que leen las
/// mismas teselas de origen pasen seguidos por la caché. El precio es esta
/// espera: los bloques de la fila de abajo terminan antes de que se escriba la
/// de arriba y retienen su salida codificada. Para que eso nunca trabe el
/// trabajo, el orden por franjas se usa solo si esta espera es chica (≤ 1/8
/// del límite) y el primer bloque cuesta como mucho la mitad del límite; y en
/// ese modo cada bloque debe caber junto a la espera completa.
fn strip_row_wait(grid: &ChunkGrid, encoder: &dyn BlockEncoder) -> u64 {
    grid.window(0, 0)
        .map(|w| encoder.cost(w))
        .unwrap_or(0)
        .saturating_mul(grid.blocks_x() as u64 * (STRIP_ROWS as u64 - 1))
}

/// Tiempo máximo para que las tareas en vuelo terminen tras un error o una
/// cancelación (liberan su memoria antes de devolver el control).
const DRAIN_DEADLINE: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(20);

fn run_job(job: MapJob, mut ctx: JobContext, start: Instant) -> Result<JobOutput> {
    let MapJob {
        inputs,
        map,
        mut sink,
        scratch,
        halo,
    } = job;
    let grid = sink.grid();
    let n = grid.len();
    // Token del trabajo: hijo del del usuario, para poder detener las tareas
    // hermanas ante un error sin cancelar al usuario.
    let token = ctx.cancel.child();
    let (tx, rx) = mpsc::channel::<BlockResult>();
    let mut in_flight = 0usize;
    let counters = Arc::new(StageCounters::default());
    let mut write_time = Duration::ZERO;
    let mut memory_wait = Duration::ZERO;
    let mut waiting_since: Option<Instant> = None;

    ctx.tracker.update("procesando bloques", 0, n, true);
    let result = (|| -> Result<()> {
        let encoder = sink.encoder();
        let out_spec = sink.spec().clone();
        let mut next_dispatch = 0usize;
        let mut next_write = 0usize;
        let mut pending: BTreeMap<usize, Encoded> = BTreeMap::new();
        let sctx = SourceCtx {
            cache: &ctx.cache,
            compute: &ctx.compute,
            budget: &ctx.budget,
        };
        let out_px_bytes = (out_spec.bands * out_spec.dtype.size_bytes()) as u64;
        let mut order: Vec<usize> = (0..n).collect();
        let row_wait = strip_row_wait(&grid, encoder.as_ref());
        let mut strips = false;
        // Bloque planificado a la espera de memoria: (ventana, planes, costo).
        let mut staged: Option<Staged> = None;
        while next_write < n {
            ctx.cancel.check()?;
            while in_flight < ctx.max_in_flight && next_dispatch < n {
                let (window, plans, cost) = match staged.take() {
                    Some(s) => s,
                    None => {
                        let window = grid.window_at(order[next_dispatch]).ok_or_else(|| {
                            FloRastError::internal("índice de bloque fuera de la grilla")
                        })?;
                        let read_window = expand(window, halo, &out_spec);
                        let plans = inputs
                            .iter()
                            .map(|s| s.plan(read_window, &sctx))
                            .collect::<Result<Vec<_>>>()?;
                        let reads: Vec<ReadCost> = plans.iter().map(|p| p.cost()).collect();
                        let px = window.pixels() as u64;
                        let (_, cost) = block_cost(
                            &reads,
                            px * out_px_bytes,
                            scratch(window),
                            encoder.cost(window),
                        );
                        if next_dispatch == 0
                            && ctx.strip_order
                            && grid.blocks_y() > 1
                            && row_wait <= ctx.budget.limit() / 8
                            && cost <= ctx.budget.limit() / 2
                        {
                            // El bloque 0 va primero en los dos órdenes.
                            order = grid.strip_order(STRIP_ROWS);
                            strips = true;
                        }
                        let need = if strips {
                            cost.saturating_add(row_wait)
                        } else {
                            cost
                        };
                        ctx.budget.check_fits(
                            need,
                            &format!("el bloque {} ({window:?})", order[next_dispatch]),
                        )?;
                        (window, plans, cost)
                    }
                };
                // Con bloques en vuelo, la memoria se libera sola al terminar
                // ellos: no se vacía la caché (los bloques siguientes la
                // reutilizan). Sin nada en vuelo, se le pide memoria.
                let reserved = if in_flight == 0 {
                    ctx.budget.try_reserve(cost)
                } else {
                    ctx.budget.try_reserve_no_reclaim(cost)
                };
                let Some(reservation) = reserved else {
                    waiting_since.get_or_insert_with(Instant::now);
                    if in_flight == 0 {
                        // Nada propio que liberar: suelta las teselas en caché
                        // que el plan retiene y vuelve a planificar (pasan a ser
                        // lecturas, cuyo costo sí se reserva).
                        drop(plans);
                    } else {
                        staged = Some((window, plans, cost));
                    }
                    break;
                };
                if let Some(t) = waiting_since.take() {
                    memory_wait += t.elapsed();
                }
                dispatch(DispatchArgs {
                    counters: Arc::clone(&counters),
                    index: order[next_dispatch],
                    window,
                    read_window: expand(window, halo, &out_spec),
                    plans,
                    reservation,
                    in_bands: inputs.iter().map(|s| s.spec().bands).collect(),
                    map: Arc::clone(&map),
                    encoder: Arc::clone(&encoder),
                    out_spec: out_spec.clone(),
                    token: token.clone(),
                    tx: tx.clone(),
                    pool: Arc::clone(&ctx.pool),
                    io: &ctx.io,
                });
                next_dispatch += 1;
                in_flight += 1;
            }
            match rx.recv_timeout(POLL) {
                Ok((i, r)) => {
                    in_flight -= 1;
                    pending.insert(i, r?);
                    while let Some((bytes, reservation)) = pending.remove(&next_write) {
                        ctx.cancel.check()?;
                        let t = Instant::now();
                        sink.write(next_write, bytes)?;
                        write_time += t.elapsed();
                        drop(reservation);
                        next_write += 1;
                        ctx.tracker
                            .update("procesando bloques", next_write, n, false);
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(FloRastError::internal("canal de resultados cerrado"));
                }
            }
        }
        Ok(())
    })();

    // Detiene las tareas restantes y espera (acotado) a que liberen memoria.
    token.cancel();
    let deadline = Instant::now() + DRAIN_DEADLINE;
    while in_flight > 0 && Instant::now() < deadline {
        if rx.recv_timeout(POLL).is_ok() {
            in_flight -= 1;
        }
    }

    match result {
        Ok(()) => {
            ctx.tracker.update("finalizando", n, n, true);
            let path = sink.commit()?;
            ctx.tracker.update("completado", n, n, true);
            Ok(JobOutput {
                path,
                blocks: n,
                elapsed: start.elapsed(),
                stages: StageTimes {
                    read: StageCounters::get(&counters.read),
                    decode: StageCounters::get(&counters.decode),
                    map: StageCounters::get(&counters.map),
                    encode: StageCounters::get(&counters.encode),
                    write: write_time,
                    memory_wait,
                },
            })
        }
        Err(e) => {
            // `sink` se descarta aquí: elimina la salida parcial.
            drop(sink);
            // Las cargas de teselas que este trabajo dejó a medias no las
            // terminará nadie: se sacan de la caché para devolver su memoria.
            ctx.cache.drop_unfinished();
            // Las que ya se estaban descomprimiendo retienen su reserva hasta
            // terminar: sin esta espera, el motor diría que hay memoria en uso.
            ctx.compute.wait_abandoned(deadline);
            let stage = if e.is_cancelled() {
                "cancelado"
            } else {
                "error"
            };
            ctx.tracker.update(stage, 0, n, true);
            Err(e)
        }
    }
}

struct DispatchArgs<'a> {
    counters: Arc<StageCounters>,
    index: usize,
    window: Window,
    read_window: Window,
    plans: Vec<Box<dyn ReadPlan>>,
    reservation: Reservation,
    in_bands: Vec<usize>,
    map: MapFn,
    encoder: Arc<dyn BlockEncoder>,
    out_spec: RasterSpec,
    token: CancelToken,
    tx: mpsc::Sender<BlockResult>,
    pool: Arc<rayon::ThreadPool>,
    io: &'a tokio::runtime::Handle,
}

fn dispatch(a: DispatchArgs<'_>) {
    let DispatchArgs {
        counters,
        index,
        window,
        read_window,
        plans,
        reservation,
        in_bands,
        map,
        encoder,
        out_spec,
        token,
        tx,
        pool,
        io,
    } = a;
    // Cada plan recibe la parte de la reserva que cubre sus cargas. `start`
    // se llama aquí, en el coordinador y en orden de bloques, para que las
    // cargas compartidas queden registradas antes de planificar el siguiente.
    let mut reservation = reservation;
    let mut starts = Vec::with_capacity(plans.len());
    for p in plans {
        let load = match reservation.split(p.cost().load) {
            Ok(l) => l,
            Err(e) => {
                let _ = tx.send((index, Err(e)));
                return;
            }
        };
        starts.push(p.start(load));
    }
    let launched = Instant::now();
    io.spawn(async move {
        let fetch_all = try_join_all(starts);
        let guarded = std::panic::AssertUnwindSafe(async {
            tokio::select! {
                biased;
                _ = token.cancelled() => Err(FloRastError::Cancelled),
                r = fetch_all => r,
            }
        })
        .catch_unwind()
        .await;
        let fetched = match guarded {
            Ok(Ok(f)) => f,
            Ok(Err(e)) => {
                drop(reservation); // antes de avisar: el motor da el bloque por terminado
                let _ = tx.send((index, Err(e)));
                return;
            }
            Err(p) => {
                drop(reservation);
                let msg = format!("panic en lectura: {}", panic_message(&*p));
                let _ = tx.send((index, Err(FloRastError::internal(msg))));
                return;
            }
        };
        StageCounters::add(&counters.read, launched);
        pool.spawn(move || {
            let r = catch(|| {
                token.check()?;
                let t = Instant::now();
                let mut blocks = Vec::with_capacity(fetched.len());
                for (f, bands) in fetched.into_iter().zip(in_bands) {
                    let b = Block {
                        window: read_window,
                        data: f.decode(&token)?,
                    };
                    b.check_shape(bands)?;
                    blocks.push(b);
                }
                StageCounters::add(&counters.decode, t);
                token.check()?;
                let t = Instant::now();
                let data = map(
                    &blocks,
                    &BlockCtx {
                        window,
                        cancel: &token,
                    },
                )?;
                drop(blocks);
                StageCounters::add(&counters.map, t);
                let out = Block { window, data };
                out.check_shape(out_spec.bands)?;
                if out.data.dtype() != out_spec.dtype {
                    return Err(FloRastError::internal(format!(
                        "la función devolvió {:?} y la salida es {:?}",
                        out.data.dtype(),
                        out_spec.dtype
                    )));
                }
                token.check()?;
                let t = Instant::now();
                let encoded = encoder.encode(&out, &token)?;
                StageCounters::add(&counters.encode, t);
                drop(out);
                // Hasta escribirse, el bloque solo ocupa su versión codificada.
                reservation.shrink_to(encoded.capacity() as u64);
                Ok((encoded, reservation))
            });
            let _ = tx.send((index, r));
        });
    });
}
