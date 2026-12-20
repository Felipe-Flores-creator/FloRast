//! `florast-py`: bindings de Python de FloRast (módulo nativo
//! `florast._florast`; la API pública está en el paquete `florast`).
//!
//! Reglas (ver `docs/DESIGN.md` §5.5):
//!
//! - **Nunca bloquear al llamador:** las funciones que hacen trabajo devuelven
//!   un [`Job`] de inmediato; búsqueda, lecturas, cálculo y escritura corren en
//!   hilos del motor.
//! - **GIL liberado:** toda llamada que pueda esperar (`Job.wait`,
//!   `Job.result`, crear un motor) corre dentro de `Python::detach`. Las demás
//!   (`progress`, `cancel`) solo leen o escriben un estado compartido.
//! - **Ningún panic cruza la frontera:** cada punto de entrada pasa por
//!   [`guard`], que convierte un panic en `florast.InternalError`.
//! - Errores tipados: cada variante de `FloRastError` es una excepción de
//!   Python (todas heredan de `florast.FloRastError`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use florast_core::{
    Engine as CoreEngine, EngineOptions, FloRastError, JobHandle, JobOutput, MemoryLimit,
    PrepareFn, Progress, RunOptions,
};
use florast_io::{CogOptions, Compression};
use florast_lidar::{Attribute, LidarReport, LidarRequest, PointStat, Returns};
use florast_sr::{Origin, Target};
use florast_stac::composite::{Composite, CompositeReport, SpectralIndex, Statistic};
use florast_vector::zonal::{Zonal, ZonalReport};
use florast_warp::{MosaicReport, MosaicRequest, Resampling, Rule};
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};

create_exception!(
    _florast,
    PyFloRastError,
    PyException,
    "Error base de FloRast."
);
create_exception!(
    _florast,
    CancelledError,
    PyFloRastError,
    "El trabajo fue cancelado."
);
create_exception!(
    _florast,
    InvalidInputError,
    PyFloRastError,
    "Parámetro no válido."
);
create_exception!(
    _florast,
    UnsupportedError,
    PyFloRastError,
    "Operación o formato no soportado."
);
create_exception!(
    _florast,
    NetworkError,
    PyFloRastError,
    "Fallo de red al leer un recurso remoto."
);
create_exception!(
    _florast,
    NotFoundError,
    PyFloRastError,
    "El recurso no existe."
);
create_exception!(
    _florast,
    CorruptFileError,
    PyFloRastError,
    "Archivo corrupto o no válido."
);
create_exception!(
    _florast,
    FileError,
    PyFloRastError,
    "Error de archivo local (permisos, disco lleno…)."
);
create_exception!(
    _florast,
    OutOfMemoryError,
    PyFloRastError,
    "Memoria insuficiente dentro del presupuesto."
);
create_exception!(
    _florast,
    InternalError,
    PyFloRastError,
    "Defecto de FloRast (incluye panics capturados)."
);

/// Convierte un error de FloRast en la excepción de Python correspondiente.
fn to_py(e: FloRastError) -> PyErr {
    let msg = e.to_string();
    match e {
        FloRastError::Cancelled => CancelledError::new_err(msg),
        FloRastError::InvalidInput(_) => InvalidInputError::new_err(msg),
        FloRastError::Unsupported { .. } => UnsupportedError::new_err(msg),
        FloRastError::Network { .. } => NetworkError::new_err(msg),
        FloRastError::NotFound { .. } => NotFoundError::new_err(msg),
        FloRastError::CorruptFile { .. } => CorruptFileError::new_err(msg),
        FloRastError::Io { .. } => FileError::new_err(msg),
        FloRastError::OutOfMemory { .. } => OutOfMemoryError::new_err(msg),
        _ => InternalError::new_err(msg),
    }
}

/// Ejecuta `f` capturando panics: ninguno cruza a Python.
fn guard<T>(f: impl FnOnce() -> PyResult<T>) -> PyResult<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => Err(InternalError::new_err(format!(
            "error interno de FloRast (por favor, repórtelo): panic: {}",
            florast_core::panic::panic_message(&*p)
        ))),
    }
}

/// Motor de FloRast: pool de cómputo, runtime de E/S y presupuesto de
/// memoria, compartidos por los trabajos que lance.
///
/// `profile`: forma simple de elegir entre memoria y velocidad:
/// - `"ahorro"`: 256 MiB y 2 hilos; deja el equipo libre, es el más lento.
/// - `"equilibrado"` (por defecto): memoria automática (la mitad de la RAM
///   disponible), núcleos − 1 hilos, 25 % de la memoria para la caché.
/// - `"rapido"`: memoria automática y 50 % para la caché de teselas: con
///   datos en la nube descarga menos veces lo mismo.
///
/// Los demás parámetros, si se dan, mandan sobre el perfil: `memory_mib`
/// (límite en MiB), `threads` (hilos de cómputo) y `cache_fraction`
/// (fracción del límite para la caché de teselas, de 0 a 1).
#[pyclass(frozen, module = "florast")]
struct Engine {
    inner: Arc<CoreEngine>,
    profile: &'static str,
}

/// (nombre, MiB, hilos, caché) de cada perfil.
fn profile_defaults(
    name: Option<&str>,
) -> PyResult<(&'static str, Option<u64>, Option<usize>, f64)> {
    let key = name.map(|n| n.trim().to_lowercase());
    match key.as_deref() {
        None | Some("equilibrado") => Ok(("equilibrado", None, None, 0.25)),
        Some("ahorro") => Ok(("ahorro", Some(256), Some(2), 0.25)),
        Some("rapido") | Some("rápido") => Ok(("rapido", None, None, 0.5)),
        Some(other) => Err(PyValueError::new_err(format!(
            "perfil desconocido '{other}': use \"ahorro\", \"equilibrado\" o \"rapido\""
        ))),
    }
}

#[pymethods]
impl Engine {
    #[new]
    #[pyo3(signature = (memory_mib=None, threads=None, cache_fraction=None, profile=None))]
    fn new(
        py: Python<'_>,
        memory_mib: Option<u64>,
        threads: Option<usize>,
        cache_fraction: Option<f64>,
        profile: Option<&str>,
    ) -> PyResult<Self> {
        guard(|| {
            let (name, p_mem, p_threads, p_cache) = profile_defaults(profile)?;
            let opts = EngineOptions {
                memory: match memory_mib.or(p_mem) {
                    Some(m) => MemoryLimit::Bytes(m.saturating_mul(1024 * 1024)),
                    None => MemoryLimit::Auto,
                },
                compute_threads: threads.or(p_threads),
                cache_fraction: cache_fraction.unwrap_or(p_cache),
                ..Default::default()
            };
            let e = py.detach(|| CoreEngine::new(opts)).map_err(to_py)?;
            Ok(Self {
                inner: Arc::new(e),
                profile: name,
            })
        })
    }

    /// Perfil con que se creó el motor.
    #[getter]
    fn profile(&self) -> &'static str {
        self.profile
    }

    /// Límite de memoria del motor, en bytes.
    #[getter]
    fn memory_limit(&self) -> u64 {
        self.inner.memory_budget().limit()
    }

    /// Memoria reservada ahora, en bytes.
    #[getter]
    fn memory_used(&self) -> u64 {
        self.inner.memory_budget().used()
    }

    /// Pico de memoria reservada desde que se creó el motor, en bytes.
    #[getter]
    fn memory_peak(&self) -> u64 {
        self.inner.memory_budget().peak()
    }

    /// Bytes retenidos por la caché de teselas (parte de `memory_used`).
    #[getter]
    fn cache_bytes(&self) -> u64 {
        self.inner.tile_cache().stats().bytes
    }

    /// Estadísticas de la caché de teselas desde que se creó el motor:
    /// `loads` (teselas leídas), `distinct` (teselas distintas entre ellas),
    /// `hits`, `misses`, `bytes` y `entries`. `loads / distinct` dice cuántas
    /// veces se leyó en promedio cada tesela (1,0 = ninguna lectura repetida).
    #[getter]
    fn cache_stats<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let s = self.inner.tile_cache().stats();
        let d = PyDict::new(py);
        d.set_item("loads", s.loads)?;
        d.set_item("distinct", s.distinct)?;
        d.set_item("hits", s.hits)?;
        d.set_item("misses", s.misses)?;
        d.set_item("bytes", s.bytes)?;
        d.set_item("entries", s.entries)?;
        Ok(d)
    }

    /// Vacía la caché de teselas y devuelve su memoria al presupuesto.
    fn clear_cache(&self) {
        self.inner.tile_cache().clear();
    }

    /// Hilos de cómputo.
    #[getter]
    fn threads(&self) -> usize {
        self.inner.compute_threads()
    }

    fn __repr__(&self) -> String {
        format!(
            "florast.Engine(profile={:?}, memory_mib={}, threads={})",
            self.profile,
            self.inner.memory_budget().limit() / (1024 * 1024),
            self.inner.compute_threads()
        )
    }
}

/// Motor compartido por defecto (se crea en el primer uso, no al importar).
fn default_engine(py: Python<'_>) -> PyResult<Arc<CoreEngine>> {
    static DEFAULT: OnceLock<Arc<CoreEngine>> = OnceLock::new();
    if let Some(e) = DEFAULT.get() {
        return Ok(Arc::clone(e));
    }
    let e = py
        .detach(|| CoreEngine::new(EngineOptions::default()))
        .map_err(to_py)?;
    Ok(Arc::clone(DEFAULT.get_or_init(|| Arc::new(e))))
}

/// Informe de la preparación de un trabajo, según su tipo.
enum JobReport {
    Composite(Arc<Mutex<CompositeReport>>),
    Zonal(Arc<Mutex<ZonalReport>>),
    Mosaic(Arc<Mutex<MosaicReport>>),
    Lidar(Arc<Mutex<LidarReport>>),
    SuperRes(Arc<Mutex<florast_sr::Report>>),
}

fn poisoned<T>(_: T) -> PyErr {
    InternalError::new_err("informe envenenado")
}

impl JobReport {
    fn warnings(&self) -> PyResult<Vec<String>> {
        Ok(match self {
            Self::Composite(r) => r.lock().map_err(poisoned)?.warnings.clone(),
            Self::Zonal(r) => r.lock().map_err(poisoned)?.warnings.clone(),
            Self::Mosaic(r) => r.lock().map_err(poisoned)?.warnings.clone(),
            Self::Lidar(r) => r.lock().map_err(poisoned)?.warnings.clone(),
            Self::SuperRes(r) => r.lock().map_err(poisoned)?.warnings.clone(),
        })
    }

    fn to_dict<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        match self {
            Self::Composite(r) => {
                let r = r.lock().map_err(poisoned)?;
                d.set_item("items", r.items)?;
                d.set_item("days", PyList::new(py, &r.days)?)?;
                d.set_item("epsg", r.epsg)?;
                d.set_item("width", r.size.0)?;
                d.set_item("height", r.size.1)?;
                let (bytes, reqs) = r.io_totals();
                d.set_item("bytes_read", bytes)?;
                d.set_item("requests", reqs)?;
                d.set_item("warnings", PyList::new(py, &r.warnings)?)?;
                d.set_item("manifest", r.manifest.to_string())?;
            }
            Self::Zonal(r) => {
                let r = r.lock().map_err(poisoned)?;
                d.set_item("features", r.features)?;
                d.set_item("features_inside", r.features_inside)?;
                d.set_item("width", r.raster_size.0)?;
                d.set_item("height", r.raster_size.1)?;
                d.set_item(
                    "window",
                    r.window.map(|w| (w.col, w.row, w.width, w.height)),
                )?;
                d.set_item("vector_bytes", r.vector_bytes)?;
                let (bytes, reqs) = r.io_totals();
                d.set_item("bytes_read", bytes)?;
                d.set_item("requests", reqs)?;
                d.set_item("warnings", PyList::new(py, &r.warnings)?)?;
            }
            Self::Mosaic(r) => {
                let r = r.lock().map_err(poisoned)?;
                d.set_item("inputs", r.inputs)?;
                d.set_item("used", r.used)?;
                d.set_item("epsg", r.epsg)?;
                d.set_item("width", r.size.0)?;
                d.set_item("height", r.size.1)?;
                d.set_item("pixel_size", r.pixel)?;
                d.set_item("nodata", r.nodata)?;
                let (bytes, reqs) = r.io_totals();
                d.set_item("bytes_read", bytes)?;
                d.set_item("requests", reqs)?;
                d.set_item("warnings", PyList::new(py, &r.warnings)?)?;
            }
            Self::Lidar(r) => {
                let r = r.lock().map_err(poisoned)?;
                d.set_item("points_read", r.points_read)?;
                d.set_item("points_used", r.points_used)?;
                let classes = PyDict::new(py);
                for (c, n) in &r.classes {
                    classes.set_item(c, n)?;
                }
                d.set_item("classes", classes)?;
                d.set_item("epsg", r.epsg)?;
                d.set_item("width", r.size.0)?;
                d.set_item("height", r.size.1)?;
                d.set_item("temp_bytes", r.temp_bytes)?;
                d.set_item("warnings", PyList::new(py, &r.warnings)?)?;
            }
            Self::SuperRes(r) => {
                let r = r.lock().map_err(poisoned)?;
                d.set_item("scene", &r.scene)?;
                d.set_item("datetime", &r.datetime)?;
                d.set_item("cloud_cover", r.cloud_cover)?;
                d.set_item("bands", PyList::new(py, &r.bands)?)?;
                d.set_item("epsg", r.epsg)?;
                d.set_item("width", r.size.0)?;
                d.set_item("height", r.size.1)?;
                d.set_item("pixel_size", r.pixel)?;
                let (bytes, reqs) = r.io_totals();
                d.set_item("bytes_read", bytes)?;
                d.set_item("requests", reqs)?;
                d.set_item("warnings", PyList::new(py, &r.warnings)?)?;
            }
        }
        Ok(d)
    }
}

/// Estado final de un trabajo, guardado para poder consultarlo varias veces.
enum Outcome {
    Running,
    Done(Result<JobOutput, FloRastError>),
}

/// Trabajo en segundo plano. Se obtiene de inmediato al lanzarlo; nunca
/// bloquea mientras no se llame a `wait`/`result`, y esas llamadas liberan el
/// GIL. Soltar el objeto sin esperar cancela el trabajo.
#[pyclass(frozen, module = "florast")]
struct Job {
    handle: JobHandle,
    outcome: Mutex<Outcome>,
    report: JobReport,
    // Mantiene vivo el motor mientras viva el trabajo.
    _engine: Arc<CoreEngine>,
}

impl Job {
    /// Espera hasta `timeout` (o sin límite) y guarda el resultado. Devuelve
    /// `true` si el trabajo terminó. Llamar con el GIL liberado.
    fn wait_inner(&self, timeout: Option<Duration>) -> bool {
        let Ok(mut out) = self.outcome.lock() else {
            return true;
        };
        if matches!(*out, Outcome::Done(_)) {
            return true;
        }
        let step = Duration::from_millis(100);
        let mut left = timeout;
        loop {
            let slice = left.map_or(step, |l| l.min(step));
            if let Some(r) = self.handle.wait_timeout(slice) {
                *out = Outcome::Done(r);
                return true;
            }
            if let Some(l) = left.as_mut() {
                *l = l.saturating_sub(slice);
                if l.is_zero() {
                    return false;
                }
            }
        }
    }
}

fn progress_dict<'py>(py: Python<'py>, p: &Progress) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("stage", &p.stage)?;
    d.set_item("fraction", p.fraction)?;
    d.set_item("blocks_done", p.blocks_done)?;
    d.set_item("blocks_total", p.blocks_total)?;
    d.set_item("elapsed", p.elapsed.as_secs_f64())?;
    d.set_item("eta", p.eta.map(|e| e.as_secs_f64()))?;
    Ok(d)
}

#[pymethods]
impl Job {
    /// Último progreso conocido (no bloquea): dict con `stage`, `fraction`,
    /// `blocks_done`, `blocks_total`, `elapsed` y `eta` (segundos o `None`).
    fn progress<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        guard(|| progress_dict(py, &self.handle.progress()))
    }

    /// Pide la cancelación (no bloquea). El trabajo se detiene en menos de
    /// 1 s, libera su memoria y borra la salida parcial.
    fn cancel(&self) {
        self.handle.cancel();
    }

    /// `True` si el trabajo terminó (con éxito, error o cancelación).
    #[getter]
    fn done(&self) -> bool {
        self.handle.is_finished()
    }

    /// Espera como máximo `timeout` segundos (`None`: sin límite) con el GIL
    /// liberado. Devuelve `True` si el trabajo terminó.
    #[pyo3(signature = (timeout=None))]
    fn wait(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<bool> {
        guard(|| {
            let t = match timeout {
                Some(s) if s.is_finite() && s >= 0.0 => Some(Duration::from_secs_f64(s)),
                Some(s) if s.is_finite() => {
                    return Err(InvalidInputError::new_err(format!("timeout {s} negativo")));
                }
                _ => None,
            };
            Ok(py.detach(|| self.wait_inner(t)))
        })
    }

    /// Espera el final (GIL liberado) y devuelve un dict con `path`, `blocks`,
    /// `elapsed` y los tiempos por etapa; si el trabajo falló o se canceló,
    /// lanza la excepción correspondiente.
    fn result<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        guard(|| {
            py.detach(|| self.wait_inner(None));
            let out = self
                .outcome
                .lock()
                .map_err(|_| InternalError::new_err("estado del trabajo envenenado"))?;
            match &*out {
                Outcome::Done(Ok(o)) => {
                    let d = PyDict::new(py);
                    d.set_item("path", o.path.to_string_lossy())?;
                    d.set_item("blocks", o.blocks)?;
                    d.set_item("elapsed", o.elapsed.as_secs_f64())?;
                    let s = PyDict::new(py);
                    let st = &o.stages;
                    for (k, v) in [
                        ("read", st.read),
                        ("decode", st.decode),
                        ("map", st.map),
                        ("encode", st.encode),
                        ("write", st.write),
                        ("memory_wait", st.memory_wait),
                    ] {
                        s.set_item(k, v.as_secs_f64())?;
                    }
                    d.set_item("stages", s)?;
                    Ok(d)
                }
                Outcome::Done(Err(e)) => Err(to_py(e.duplicate())),
                Outcome::Running => Err(InternalError::new_err("el trabajo no terminó")),
            }
        })
    }

    /// Avisos del trabajo (escenas omitidas, etc.), como lista de textos.
    fn warnings<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        guard(|| PyList::new(py, self.report.warnings()?))
    }

    /// Lo que la preparación averiguó (dict). Composición: ítems
    /// encontrados, días usados, grilla, bytes leídos y pedidos, avisos y el
    /// manifiesto de escenas (JSON). Estadísticas zonales: elementos, cuántos
    /// tocan el ráster, ventana leída, memoria vectorial, bytes leídos y
    /// avisos.
    fn report<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        guard(|| self.report.to_dict(py))
    }

    fn __repr__(&self) -> String {
        let p = self.handle.progress();
        format!(
            "florast.Job(stage={:?}, fraction={:.3})",
            p.stage, p.fraction
        )
    }
}

/// Callback de progreso de Python: se llama desde un hilo del motor tomando
/// el GIL un instante, como máximo una vez por intervalo del motor (100 ms).
/// Sus excepciones se informan con `sys.unraisablehook` y no detienen el
/// trabajo. No debe tocar la interfaz de Qt: en QGIS, usar el sondeo de
/// `Job.progress()` desde el hilo de la tarea.
fn progress_callback(cb: Py<PyAny>) -> florast_core::ProgressFn {
    Arc::new(move |p: &Progress| {
        Python::attach(|py| {
            let r = progress_dict(py, p).and_then(|d| cb.call1(py, (d,)));
            if let Err(e) = r {
                e.write_unraisable(py, None);
            }
        });
    })
}

/// Composición temporal de un índice espectral desde un catálogo STAC (el
/// caso emblemático). Vuelve de inmediato con un `Job`.
#[pyfunction]
#[pyo3(signature = (
    bbox=None, datetime=None, output=None, *, aoi=None, index="ndvi", statistic="median",
    max_cloud=None, scl_exclude=None, utm_zone=None, resolution=10.0,
    catalog=None, collection=None, skip_failed=false, tile_size=512,
    deflate_level=6, engine=None, on_progress=None
))]
#[allow(clippy::too_many_arguments)]
fn composite(
    py: Python<'_>,
    bbox: Option<[f64; 4]>,
    datetime: Option<&str>,
    output: Option<PathBuf>,
    aoi: Option<PathBuf>,
    index: &str,
    statistic: &str,
    max_cloud: Option<f64>,
    scl_exclude: Option<Vec<f64>>,
    utm_zone: Option<u8>,
    resolution: f64,
    catalog: Option<String>,
    collection: Option<String>,
    skip_failed: bool,
    tile_size: usize,
    deflate_level: u32,
    engine: Option<&Bound<'_, Engine>>,
    on_progress: Option<Py<PyAny>>,
) -> PyResult<Job> {
    guard(|| {
        let bbox = match (bbox, &aoi) {
            (Some(b), None) => b,
            (None, Some(_)) => [0.0; 4],
            (Some(_), Some(_)) => {
                return Err(InvalidInputError::new_err(
                    "dé bbox o aoi, no ambos (con aoi, la región es su envolvente)",
                ));
            }
            (None, None) => {
                return Err(InvalidInputError::new_err(
                    "falta la región: dé bbox=(oeste, sur, este, norte) o aoi='poligono.geojson'",
                ));
            }
        };
        let datetime = datetime.ok_or_else(|| {
            InvalidInputError::new_err(
                "falta datetime ('AAAA-MM-DDT00:00:00Z/AAAA-MM-DDT23:59:59Z')",
            )
        })?;
        let output =
            output.ok_or_else(|| InvalidInputError::new_err("falta output (ruta .tif)"))?;
        let mut req = Composite::new(bbox, datetime, output);
        req.aoi = aoi;
        req.index = SpectralIndex::parse(index).map_err(to_py)?;
        req.statistic = Statistic::parse(statistic).map_err(to_py)?;
        req.max_cloud = max_cloud;
        if let Some(s) = scl_exclude {
            req.scl_exclude = s;
        }
        req.utm_zone = utm_zone;
        req.resolution = resolution;
        if let Some(c) = catalog {
            req.catalog = c;
        }
        if let Some(c) = collection {
            req.collection = c;
        }
        req.skip_failed = skip_failed;
        req.cog = CogOptions {
            tile_size,
            compression: if deflate_level == 0 {
                Compression::None
            } else {
                Compression::Deflate {
                    level: deflate_level.min(9),
                }
            },
            ..CogOptions::default()
        };
        let engine = match engine {
            Some(e) => Arc::clone(&e.get().inner),
            None => default_engine(py)?,
        };
        let report = Arc::new(Mutex::new(CompositeReport::default()));
        let rep = Arc::clone(&report);
        let run = RunOptions {
            progress: on_progress.map(progress_callback),
            ..RunOptions::default()
        };
        let handle = engine
            .spawn_prepared(
                Box::new(move |p| florast_stac::composite::prepare(&req, p, &rep)),
                run,
            )
            .map_err(to_py)?;
        Ok(Job {
            handle,
            outcome: Mutex::new(Outcome::Running),
            report: JobReport::Composite(report),
            _engine: engine,
        })
    })
}

/// Estadísticas zonales: resume la banda `band` de un ráster (COG o GeoTIFF
/// en mosaicos, local o `http(s)://`) dentro de cada polígono de un GeoJSON
/// y escribe un CSV con `fid`, los atributos y `_count`, `_sum`, `_mean`,
/// `_min`, `_max`, `_stdev`. Vuelve de inmediato con un `Job`.
#[pyfunction]
#[pyo3(signature = (raster, zones, output, *, band=1, block_size=512, engine=None, on_progress=None))]
#[allow(clippy::too_many_arguments)]
fn zonal_stats(
    py: Python<'_>,
    raster: &str,
    zones: PathBuf,
    output: PathBuf,
    band: usize,
    block_size: usize,
    engine: Option<&Bound<'_, Engine>>,
    on_progress: Option<Py<PyAny>>,
) -> PyResult<Job> {
    guard(|| {
        let mut req = Zonal::new(raster, zones, output);
        req.band = band;
        req.block_size = block_size;
        let engine = match engine {
            Some(e) => Arc::clone(&e.get().inner),
            None => default_engine(py)?,
        };
        let report = Arc::new(Mutex::new(ZonalReport::default()));
        let rep = Arc::clone(&report);
        let run = RunOptions {
            progress: on_progress.map(progress_callback),
            ..RunOptions::default()
        };
        let handle = engine
            .spawn_prepared(
                Box::new(move |p| florast_vector::zonal::prepare(&req, p, &rep)),
                run,
            )
            .map_err(to_py)?;
        Ok(Job {
            handle,
            outcome: Mutex::new(Outcome::Running),
            report: JobReport::Zonal(report),
            _engine: engine,
        })
    })
}

/// Opciones de escritura comunes.
fn cog_options(tile_size: usize, deflate_level: u32) -> CogOptions {
    CogOptions {
        tile_size,
        compression: if deflate_level == 0 {
            Compression::None
        } else {
            Compression::Deflate {
                level: deflate_level.min(9),
            }
        },
        ..CogOptions::default()
    }
}

/// Lanza un trabajo en `engine` (o en el motor compartido).
fn launch(
    py: Python<'_>,
    engine: Option<&Bound<'_, Engine>>,
    on_progress: Option<Py<PyAny>>,
    prepare: PrepareFn,
    report: JobReport,
) -> PyResult<Job> {
    let engine = match engine {
        Some(e) => Arc::clone(&e.get().inner),
        None => default_engine(py)?,
    };
    let run = RunOptions {
        progress: on_progress.map(progress_callback),
        ..RunOptions::default()
    };
    let handle = engine.spawn_prepared(prepare, run).map_err(to_py)?;
    Ok(Job {
        handle,
        outcome: Mutex::new(Outcome::Running),
        report,
        _engine: engine,
    })
}

/// Mosaico: une varios rásters (GeoTIFF en teselas o COG, locales o
/// `http(s)://`) en un COG, sin cargar ninguno completo en memoria. Pueden
/// tener distinto CRS, resolución y valor sin dato; deben coincidir en número
/// de bandas y tipo. Vuelve de inmediato con un `Job`.
///
/// `method`: qué queda donde hay varios: `"first"` (el primero de la lista),
/// `"last"`, `"min"` o `"max"`. `resampling`: `"nearest"`, `"bilinear"` o
/// `"cubic"`. Sin `epsg` ni `resolution`, la salida usa los del primer
/// archivo. `bbox` (oeste, sur, este, norte, en grados) recorta. `nodata`: el
/// valor sin dato de la salida y de los archivos que no declaran uno.
#[pyfunction]
#[pyo3(signature = (
    rasters, output, *, method="first", resampling="nearest", epsg=None, resolution=None,
    bbox=None, nodata=None, tile_size=512, deflate_level=6, engine=None, on_progress=None
))]
#[allow(clippy::too_many_arguments)]
fn mosaic(
    py: Python<'_>,
    rasters: Vec<PathBuf>,
    output: PathBuf,
    method: &str,
    resampling: &str,
    epsg: Option<u32>,
    resolution: Option<f64>,
    bbox: Option<[f64; 4]>,
    nodata: Option<f64>,
    tile_size: usize,
    deflate_level: u32,
    engine: Option<&Bound<'_, Engine>>,
    on_progress: Option<Py<PyAny>>,
) -> PyResult<Job> {
    guard(|| {
        let mut inputs: Vec<String> = rasters
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect();
        let rule = match method {
            "first" => Rule::First,
            "last" => {
                inputs.reverse();
                Rule::First
            }
            "min" => Rule::Min,
            "max" => Rule::Max,
            o => {
                return Err(InvalidInputError::new_err(format!(
                    "method '{o}' desconocido: use first, last, min o max"
                )));
            }
        };
        let mut req = MosaicRequest::new(inputs, output);
        req.rule = rule;
        req.resampling = match resampling {
            "nearest" => Resampling::Nearest,
            "bilinear" => Resampling::Bilinear,
            "cubic" => Resampling::Cubic,
            o => {
                return Err(InvalidInputError::new_err(format!(
                    "resampling '{o}' desconocido: use nearest, bilinear o cubic"
                )));
            }
        };
        req.epsg = epsg;
        req.resolution = resolution;
        req.bbox = bbox;
        req.nodata = nodata;
        req.cog = cog_options(tile_size, deflate_level);
        let report = Arc::new(Mutex::new(MosaicReport::default()));
        let rep = Arc::clone(&report);
        launch(
            py,
            engine,
            on_progress,
            Box::new(move |p| florast_warp::merge::prepare(&req, p, &rep)),
            JobReport::Mosaic(report),
        )
    })
}

/// Nubes de puntos LAS/LAZ a ráster: resume los puntos de cada celda en un
/// COG, sin cargar la nube en memoria. Vuelve de inmediato con un `Job`.
///
/// `resolution` es el lado de la celda en unidades del CRS de los archivos.
/// `statistic`: `"max"`, `"min"`, `"mean"`, `"count"` o `"density"`.
/// `attribute`: `"z"` o `"intensity"`. `classes`: clases ASPRS que se usan
/// (p. ej. `[2]`, suelo); por defecto, todas menos el ruido (7 y 18).
/// `returns`: `"all"`, `"first"` o `"last"`. `bounds` (xmin, ymin, xmax,
/// ymax) recorta, en el CRS de los archivos. Usa espacio temporal junto a la
/// salida: 8 bytes por punto.
#[pyfunction]
#[pyo3(signature = (
    files, output, *, resolution, statistic="max", attribute="z", classes=None, returns="all",
    epsg=None, bounds=None, tile_size=512, deflate_level=6, engine=None, on_progress=None
))]
#[allow(clippy::too_many_arguments)]
fn lidar_to_raster(
    py: Python<'_>,
    files: Vec<PathBuf>,
    output: PathBuf,
    resolution: f64,
    statistic: &str,
    attribute: &str,
    classes: Option<Vec<u16>>,
    returns: &str,
    epsg: Option<u32>,
    bounds: Option<[f64; 4]>,
    tile_size: usize,
    deflate_level: u32,
    engine: Option<&Bound<'_, Engine>>,
    on_progress: Option<Py<PyAny>>,
) -> PyResult<Job> {
    guard(|| {
        let mut req = LidarRequest::new(files, output, resolution);
        req.statistic = PointStat::parse(statistic).map_err(to_py)?;
        req.attribute = Attribute::parse(attribute).map_err(to_py)?;
        req.returns = Returns::parse(returns).map_err(to_py)?;
        // `u16` y no `u8`: PyO3 convierte `bytes` en Vec<u8> sin avisar.
        req.classes = classes
            .map(|v| v.into_iter().map(u8::try_from).collect())
            .transpose()
            .map_err(|_| InvalidInputError::new_err("classes: las clases van de 0 a 255"))?;
        req.epsg = epsg;
        req.bounds = bounds;
        req.cog = cog_options(tile_size, deflate_level);
        let report = Arc::new(Mutex::new(LidarReport::default()));
        let rep = Arc::clone(&report);
        launch(
            py,
            engine,
            on_progress,
            Box::new(move |p| florast_lidar::prepare(&req, p, &rep)),
            JobReport::Lidar(report),
        )
    })
}

/// Archivo de una banda: ruta o URL, o `(ruta, número de banda desde 1)`.
#[derive(FromPyObject)]
enum BandFile {
    Path(PathBuf),
    Numbered(PathBuf, usize),
}

/// Un índice o varios.
#[derive(FromPyObject)]
enum IndexArg {
    One(String),
    Many(Vec<String>),
}

/// Superresolución de Sentinel-2 con aprendizaje automático, por bloques y
/// dentro del límite de memoria del motor. Vuelve de inmediato con un `Job`.
///
/// Sin `index` escribe las bandas (`resolution=10` por defecto).
/// `resolution=2.5`: B04, B03, B02 y B08 de 10 m a 2,5 m.
/// `resolution=10`: las seis bandas de 20 m a 10 m, junto a las cuatro de
/// 10 m sin cambios (orden: B02, B03, B04, B05, B06, B07, B08, B8A, B11, B12).
/// `resolution=5`: las diez bandas a 5 m, en ese mismo orden.
///
/// Con `index` escribe índices calculados con las bandas ya afinadas: un
/// nombre o una lista (f32, uno por banda de la salida), a 5 m si no se
/// indica `resolution`. Todos salen a 10 y 5 m: `ndvi`, `gndvi`, `savi`,
/// `evi`, `ndwi`, `nbr`, `ndmi`, `ndre`, `mndwi` y `ndbi`. Los cinco
/// primeros llegan también a 2,5 m.
///
/// Entrada, una de dos: `bbox` (oeste, sur, este, norte, en grados) y
/// `datetime`, y se usa la escena menos nubosa que cubre la región; o `bands`,
/// un dict de banda (`"B04"` o `"red"`…) a ruta, URL o `(ruta, número)`, con
/// `bbox` opcional para recortar.
///
/// El promedio de los píxeles finos dentro de cada píxel original es el valor
/// original. El detalle añadido es una estimación de la red, no una medición.
#[pyfunction]
#[pyo3(signature = (
    output, *, resolution=None, index=None, bbox=None, datetime=None, bands=None, max_cloud=None,
    scale=None, offset=None, catalog=None, collection=None, tile_size=512, deflate_level=6, engine=None,
    on_progress=None
))]
#[allow(clippy::too_many_arguments)]
fn super_resolve(
    py: Python<'_>,
    output: PathBuf,
    resolution: Option<f64>,
    index: Option<IndexArg>,
    bbox: Option<[f64; 4]>,
    datetime: Option<&str>,
    bands: Option<HashMap<String, BandFile>>,
    max_cloud: Option<f64>,
    scale: Option<f64>,
    offset: Option<f64>,
    catalog: Option<String>,
    collection: Option<String>,
    tile_size: usize,
    deflate_level: u32,
    engine: Option<&Bound<'_, Engine>>,
    on_progress: Option<Py<PyAny>>,
) -> PyResult<Job> {
    guard(|| {
        let origin = match (bands, datetime, bbox) {
            (Some(_), Some(_), _) => {
                return Err(InvalidInputError::new_err(
                    "dé bands o datetime, no ambos (datetime es para buscar la escena)",
                ));
            }
            (Some(b), None, _) => {
                let mut files = florast_sr::Files::new();
                for (name, f) in b {
                    let (path, n) = match f {
                        BandFile::Path(p) => (p, 1),
                        BandFile::Numbered(p, n) => (p, n),
                    };
                    let key = florast_sr::band_name(&name).map_err(to_py)?;
                    let file = (path.to_string_lossy().into_owned(), n);
                    if files.insert(key, file).is_some() {
                        return Err(InvalidInputError::new_err(format!(
                            "la banda {key} está dos veces en bands"
                        )));
                    }
                }
                Origin::Files(files)
            }
            (None, Some(d), Some(_)) => {
                let mut o = Origin::earth_search(d);
                if let Origin::Catalog {
                    url,
                    collection: c,
                    max_cloud: m,
                    ..
                } = &mut o
                {
                    if let Some(v) = catalog {
                        *url = v;
                    }
                    if let Some(v) = collection {
                        *c = v;
                    }
                    *m = max_cloud;
                }
                o
            }
            _ => {
                return Err(InvalidInputError::new_err(
                    "falta la entrada: dé bbox y datetime para buscar una escena, o bands={'B04': \
                     'ruta.tif', …}",
                ));
            }
        };
        let names = match index {
            None => Vec::new(),
            Some(IndexArg::One(s)) => vec![s],
            Some(IndexArg::Many(v)) if v.is_empty() => {
                return Err(InvalidInputError::new_err(
                    "index está vacío: dé al menos un índice, o no lo indique para obtener las \
                     bandas",
                ));
            }
            Some(IndexArg::Many(v)) => v,
        };
        let indices = names
            .iter()
            .map(|s| SpectralIndex::parse(s))
            .collect::<Result<Vec<_>, _>>()
            .map_err(to_py)?;
        let target = match resolution {
            Some(r) => Target::parse(r),
            None if indices.is_empty() => Ok(Target::M10),
            None => Ok(Target::M5),
        }
        .map_err(to_py)?;
        let mut req = florast_sr::Request::new(origin, output, target);
        req.indices = indices;
        req.bbox = bbox;
        req.scale = scale;
        req.offset = offset;
        req.cog = cog_options(tile_size, deflate_level);
        let report = Arc::new(Mutex::new(florast_sr::Report::default()));
        let rep = Arc::clone(&report);
        launch(
            py,
            engine,
            on_progress,
            Box::new(move |p| florast_sr::prepare(&req, p, &rep)),
            JobReport::SuperRes(report),
        )
    })
}

/// Versión de FloRast.
#[pyfunction]
fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[pymodule]
fn _florast(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    m.add_class::<Engine>()?;
    m.add_class::<Job>()?;
    m.add_function(wrap_pyfunction!(composite, m)?)?;
    m.add_function(wrap_pyfunction!(zonal_stats, m)?)?;
    m.add_function(wrap_pyfunction!(mosaic, m)?)?;
    m.add_function(wrap_pyfunction!(lidar_to_raster, m)?)?;
    m.add_function(wrap_pyfunction!(super_resolve, m)?)?;
    m.add_function(wrap_pyfunction!(version, m)?)?;
    m.add("FloRastError", py.get_type::<PyFloRastError>())?;
    m.add("CancelledError", py.get_type::<CancelledError>())?;
    m.add("InvalidInputError", py.get_type::<InvalidInputError>())?;
    m.add("UnsupportedError", py.get_type::<UnsupportedError>())?;
    m.add("NetworkError", py.get_type::<NetworkError>())?;
    m.add("NotFoundError", py.get_type::<NotFoundError>())?;
    m.add("CorruptFileError", py.get_type::<CorruptFileError>())?;
    m.add("FileError", py.get_type::<FileError>())?;
    m.add("OutOfMemoryError", py.get_type::<OutOfMemoryError>())?;
    m.add("InternalError", py.get_type::<InternalError>())?;
    Ok(())
}
