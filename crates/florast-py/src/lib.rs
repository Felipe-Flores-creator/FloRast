// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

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

mod view;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use florast_core::{
    CancelToken, Engine as CoreEngine, EngineOptions, FloRastError, JobHandle, JobOutput, MemoryLimit,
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
    Segment(Box<florast_ml::ModelInfo>),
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
            Self::Segment(_) => Vec::new(),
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
            Self::Segment(i) => {
                d.set_item("arch", &i.arch)?;
                d.set_item("classes", PyList::new(py, &i.classes)?)?;
                d.set_item("bands", i.in_channels)?;
                d.set_item("warnings", PyList::empty(py))?;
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

/// Metadatos de un modelo FloRast (`.safetensors`): arquitectura, bandas,
/// clases, normalización, tamaño de píxel y tesela recomendada. Lee solo la
/// cabecera del archivo.
#[pyfunction]
fn model_info<'py>(py: Python<'py>, model: PathBuf) -> PyResult<Bound<'py, PyDict>> {
    guard(|| {
        let i = florast_ml::ModelInfo::read(&model).map_err(to_py)?;
        let d = PyDict::new(py);
        d.set_item("arch", &i.arch)?;
        d.set_item("bands", i.in_channels)?;
        d.set_item("classes", PyList::new(py, &i.classes)?)?;
        d.set_item("mean", PyList::new(py, &i.mean)?)?;
        d.set_item("std", PyList::new(py, &i.std)?)?;
        d.set_item("pixel_size", i.pixel_size)?;
        d.set_item("tile", i.tile)?;
        d.set_item("resnet", i.resnet)?;
        if let Some(c) = &i.classic {
            let names: Vec<String> = c.features.list().iter().map(|f| f.name()).collect();
            d.set_item("features", PyList::new(py, names)?)?;
            let params = PyDict::new(py);
            for (k, v) in &c.params {
                match (v.as_u64(), v.as_str()) {
                    (Some(n), _) => params.set_item(k, n)?,
                    (_, Some(s)) => params.set_item(k, s)?,
                    _ => params.set_item(k, v.as_f64())?,
                }
            }
            d.set_item("params", params)?;
        }
        Ok(d)
    })
}

/// Segmentación semántica de un ráster completo con un modelo FloRast
/// (`.safetensors` entrenado con FloRast o con PyTorch y sus metadatos), por
/// teselas con solape y ventana de Hann: el resultado no depende del tamaño
/// de bloque. Escribe un COG con la clase de cada píxel (255 = sin dato) o,
/// con `probabilities=True`, una banda de probabilidad por clase. Vuelve de
/// inmediato con un `Job`.
#[pyfunction]
#[pyo3(signature = (
    raster, model, output, *, tile=None, overlap=None, probabilities=false,
    tile_size=512, deflate_level=6, engine=None, on_progress=None
))]
#[allow(clippy::too_many_arguments)]
fn segment(
    py: Python<'_>,
    raster: &str,
    model: PathBuf,
    output: PathBuf,
    tile: Option<usize>,
    overlap: Option<usize>,
    probabilities: bool,
    tile_size: usize,
    deflate_level: u32,
    engine: Option<&Bound<'_, Engine>>,
    on_progress: Option<Py<PyAny>>,
) -> PyResult<Job> {
    guard(|| {
        let info = florast_ml::ModelInfo::read(&model).map_err(to_py)?;
        let req = florast_ml::SegmentRequest {
            input: raster.to_string(),
            model,
            output,
            tile,
            overlap,
            probabilities,
            cog: cog_options(tile_size, deflate_level),
        };
        launch(
            py,
            engine,
            on_progress,
            Box::new(move |p| florast_ml::prepare_segment(&req, p)),
            JobReport::Segment(Box::new(info)),
        )
    })
}

type Slot<T> = Arc<Mutex<Option<Result<T, FloRastError>>>>;

/// Trabajo en un hilo propio, para lo que no es un `MapJob` del motor
/// (detección y entrenamiento). Soltarlo sin esperar lo cancela, como `Job`.
struct Background<T> {
    result: Slot<T>,
    cancel: CancelToken,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl<T: Send + 'static> Background<T> {
    fn spawn(
        name: &str,
        work: impl FnOnce(&CancelToken) -> Result<T, FloRastError> + Send + 'static,
    ) -> PyResult<Self> {
        let result: Slot<T> = Arc::new(Mutex::new(None));
        let cancel = CancelToken::new();
        let (slot, token) = (Arc::clone(&result), cancel.clone());
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&token)))
                    .unwrap_or_else(|p| {
                        Err(FloRastError::internal(format!(
                            "panic: {}",
                            florast_core::panic::panic_message(&*p)
                        )))
                    });
                if let Ok(mut s) = slot.lock() {
                    *s = Some(r);
                }
            })
            .map_err(|e| InternalError::new_err(format!("no se pudo crear el hilo: {e}")))?;
        Ok(Self {
            result,
            cancel,
            thread: Mutex::new(Some(thread)),
        })
    }

    fn finished(&self) -> bool {
        self.result.lock().map(|r| r.is_some()).unwrap_or(true)
    }

    fn wait_inner(&self, timeout: Option<Duration>) -> bool {
        let start = std::time::Instant::now();
        while !self.finished() {
            if timeout.is_some_and(|t| start.elapsed() >= t) {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        if let Ok(mut t) = self.thread.lock()
            && let Some(h) = t.take()
        {
            let _ = h.join();
        }
        true
    }

    /// Espera con el GIL liberado; `timeout` en segundos.
    fn wait(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<bool> {
        let t = match timeout {
            Some(s) => Some(
                Duration::try_from_secs_f64(s)
                    .map_err(|_| PyValueError::new_err("timeout debe ser ≥ 0"))?,
            ),
            None => None,
        };
        Ok(py.detach(|| self.wait_inner(t)))
    }

    /// Espera y convierte el resultado con `f`.
    fn result<R>(&self, py: Python<'_>, f: impl FnOnce(&T) -> PyResult<R>) -> PyResult<R> {
        py.detach(|| self.wait_inner(None));
        match &*self.result.lock().map_err(poisoned)? {
            Some(Ok(v)) => f(v),
            Some(Err(e)) => Err(to_py(e.duplicate())),
            None => Err(InternalError::new_err("el trabajo no terminó")),
        }
    }
}

impl<T> Drop for Background<T> {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Avance de una detección.
struct DetectState {
    done: AtomicUsize,
    total: AtomicUsize,
}

/// Detección de árboles en segundo plano (ver `detect_trees`). Se usa como
/// `Job`: `progress()`, `cancel()`, `done`, `wait(timeout)` y `result()`, que
/// devuelve la lista de cajas.
#[pyclass(frozen, module = "florast")]
struct DetectJob {
    state: Arc<DetectState>,
    task: Background<Vec<florast_ml::Detection>>,
    _engine: Arc<CoreEngine>,
}

#[pymethods]
impl DetectJob {
    /// `{"done": parches hechos, "total": parches}`.
    fn progress<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let d = PyDict::new(py);
        d.set_item("done", self.state.done.load(Ordering::Relaxed))?;
        d.set_item("total", self.state.total.load(Ordering::Relaxed))?;
        Ok(d)
    }

    /// Pide cancelar (se detiene antes del siguiente parche).
    fn cancel(&self) {
        self.task.cancel.cancel();
    }

    /// `True` si terminó (bien, con error o cancelada).
    #[getter]
    fn done(&self) -> bool {
        self.task.finished()
    }

    /// Espera hasta `timeout` segundos (o sin límite) con el GIL liberado.
    #[pyo3(signature = (timeout=None))]
    fn wait(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<bool> {
        guard(|| self.task.wait(py, timeout))
    }

    /// Espera y devuelve las cajas: lista de dicts con `x0`, `y0`, `x1`, `y1`
    /// (píxeles del ráster), `score` y `class`.
    fn result<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        guard(|| {
            self.task.result(py, |v| {
                let out = PyList::empty(py);
                for b in v {
                    let d = PyDict::new(py);
                    d.set_item("x0", b.x0)?;
                    d.set_item("y0", b.y0)?;
                    d.set_item("x1", b.x1)?;
                    d.set_item("y1", b.y1)?;
                    d.set_item("score", b.score)?;
                    d.set_item("class", b.class)?;
                    out.append(d)?;
                }
                Ok(out)
            })
        })
    }

    fn __repr__(&self) -> String {
        format!(
            "DetectJob(parches {}/{}, terminado={})",
            self.state.done.load(Ordering::Relaxed),
            self.state.total.load(Ordering::Relaxed),
            self.task.finished()
        )
    }
}

/// Detección de árboles con DeepForest (RetinaNet ResNet-50 FPN, pesos
/// `weecology/deepforest-tree`, licencia MIT) en Rust, sin PyTorch. `model`
/// es el `model.safetensors` de DeepForest, o un detector entrenado con
/// `train_detector` (`detect_objects` es la misma función). Recorre el ráster RGB (bandas
/// 1 a 3, 8 bits) en parches de `patch` píxeles con solape `patch_overlap`,
/// como `predict_tile` de DeepForest; la memoria de cada parche se reserva en
/// el presupuesto del motor. Con `output` (`.geojson`) escribe las cajas en
/// coordenadas del mapa. Vuelve de inmediato con un `DetectJob`.
///
/// Por defecto el nodata del ráster se ignora, como en DeepForest (en fotos
/// de 8 bits suele ser 255, que también es el blanco); `use_nodata=True` lo
/// respeta.
///
/// `shape="ellipse"` escribe en el GeoJSON la elipse inscrita en cada caja,
/// más parecida a una copa: se corrige en QGIS y sirve de etiquetas para
/// `train_segmenter` con `class_property="class"`.
#[pyfunction]
#[pyo3(signature = (
    raster, model, output=None, *, score_thresh=0.1, nms_thresh=0.05, patch=None,
    patch_overlap=0.05, tile_nms=0.15, use_nodata=false, label="arbol", shape="box",
    engine=None
))]
#[allow(clippy::too_many_arguments)]
fn detect_trees(
    py: Python<'_>,
    raster: String,
    model: PathBuf,
    output: Option<PathBuf>,
    score_thresh: f32,
    nms_thresh: f32,
    patch: Option<usize>,
    patch_overlap: f32,
    tile_nms: f32,
    use_nodata: bool,
    label: &str,
    shape: &str,
    engine: Option<&Bound<'_, Engine>>,
) -> PyResult<DetectJob> {
    let label = label.to_string();
    guard(|| {
        let outline = match shape {
            "box" => florast_ml::Outline::Box,
            "ellipse" => florast_ml::Outline::Ellipse,
            o => {
                return Err(PyValueError::new_err(format!(
                    "figura desconocida '{o}': use \"box\" o \"ellipse\""
                )));
            }
        };
        let engine = match engine {
            Some(e) => Arc::clone(&e.get().inner),
            None => default_engine(py)?,
        };
        let opts = florast_ml::DetectOptions {
            score_thresh,
            nms_thresh,
            patch_overlap,
            tile_nms,
            use_nodata,
            ..Default::default()
        };
        let state = Arc::new(DetectState {
            done: AtomicUsize::new(0),
            total: AtomicUsize::new(0),
        });
        let (st, eng) = (Arc::clone(&state), Arc::clone(&engine));
        let task = Background::spawn("florast-detect", move |cancel| {
            let weights = std::fs::metadata(&model)
                .map_err(|e| FloRastError::io(&model, e))?
                .len();
            let budget = eng.memory_budget();
            let _w = budget
                .try_reserve(2 * weights)
                .ok_or_else(|| FloRastError::OutOfMemory {
                    needed: 2 * weights,
                    context: "los pesos del detector: aumente el límite de memoria".into(),
                })?;
            // Un detector entrenado con FloRast dice sus clases y su parche.
            let info = florast_ml::detector_info(&model, &label)?;
            let mut opts = opts;
            opts.patch = patch.or(info.tile).unwrap_or(opts.patch);
            opts.min_size = info.min_size.unwrap_or(opts.min_size);
            opts.max_size = opts.max_size.max(opts.min_size);
            let net = florast_ml::RetinaNetModel::load_safetensors(info.classes.len(), &model)?;
            let ctx = florast_core::SourceCtx {
                cache: eng.tile_cache(),
                compute: eng.compute(),
                budget,
            };
            eng.io_handle().block_on(async {
                let src =
                    florast_io::CogSource::open(&raster, &florast_io::StoreOptions::default())
                        .await?;
                let spec = florast_core::BlockSource::spec(&src).clone();
                let det = net
                    .detect_raster_progress(&src, &opts, &ctx, cancel, &|d, t| {
                        st.done.store(d, Ordering::Relaxed);
                        st.total.store(t, Ordering::Relaxed);
                    })
                    .await?;
                if let Some(out) = &output {
                    let g = florast_ml::to_geojson_with(
                        &det,
                        &spec.transform,
                        &spec.crs,
                        &info.classes,
                        outline,
                    );
                    std::fs::write(out, g).map_err(|e| FloRastError::io(out, e))?;
                }
                Ok(det)
            })
        })?;
        Ok(DetectJob {
            state,
            task,
            _engine: engine,
        })
    })
}

/// Avance de un entrenamiento.
#[derive(Default)]
struct TrainState {
    stage: &'static str,
    done: usize,
    total: usize,
    epochs: Vec<Epoch>,
}

/// Una época, de segmentación o de detección.
#[derive(Clone)]
enum Epoch {
    Segment(florast_ml::EpochReport),
    Detect(florast_ml::DetectorEpoch),
}

/// Resultado de un entrenamiento.
enum Trained {
    Segment(florast_ml::FitReport),
    Detect(florast_ml::DetectorReport),
    Classify(florast_ml::ClassifierReport),
}

/// Resultado de `train_classifier`.
fn classifier_dict<'py>(
    py: Python<'py>,
    r: &florast_ml::ClassifierReport,
) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    let names = &r.info.classes;
    d.set_item("classes", PyList::new(py, names)?)?;
    let samples = PyDict::new(py);
    for ((k, used), all) in names.iter().zip(&r.samples).zip(&r.available) {
        let one = PyDict::new(py);
        one.set_item("used", used)?;
        one.set_item("available", all)?;
        samples.set_item(k, one)?;
    }
    d.set_item("samples", samples)?;
    d.set_item("block", r.block)?;
    let importance = PyDict::new(py);
    for (k, v) in &r.importance {
        importance.set_item(k, v)?;
    }
    d.set_item("importance", importance)?;
    for (k, m) in [("val", &r.val), ("test", &r.test)] {
        let m = m.as_ref().map(|m| class_metrics(py, names, m)).transpose()?;
        d.set_item(k, m)?;
    }
    d.set_item("warnings", PyList::new(py, &r.warnings)?)?;
    Ok(d)
}

fn detect_metrics<'py>(
    py: Python<'py>,
    m: &florast_ml::DetectMetrics,
) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    d.set_item("map", m.map)?;
    d.set_item("precision", m.precision)?;
    d.set_item("recall", m.recall)?;
    d.set_item("objects", m.objects)?;
    d.set_item("detected", m.detected)?;
    Ok(d)
}

fn chip_counts<'py>(py: Python<'py>, chips: [usize; 3]) -> PyResult<Bound<'py, PyDict>> {
    let c = PyDict::new(py);
    for (k, n) in ["train", "val", "test"].iter().zip(chips) {
        c.set_item(k, n)?;
    }
    Ok(c)
}

fn class_metrics<'py>(
    py: Python<'py>,
    names: &[String],
    m: &[florast_ml::ClassMetrics],
) -> PyResult<Bound<'py, PyDict>> {
    let out = PyDict::new(py);
    for (n, c) in names.iter().zip(m) {
        let d = PyDict::new(py);
        d.set_item("iou", c.iou)?;
        d.set_item("f1", c.f1)?;
        d.set_item("precision", c.precision)?;
        d.set_item("recall", c.recall)?;
        d.set_item("pixels", c.support)?;
        out.set_item(n, d)?;
    }
    Ok(out)
}

fn epoch_dict<'py>(py: Python<'py>, e: &Epoch) -> PyResult<Bound<'py, PyDict>> {
    let d = PyDict::new(py);
    match e {
        Epoch::Segment(e) => {
            d.set_item("epoch", e.epoch)?;
            d.set_item("train_loss", e.train_loss)?;
            d.set_item("val_mean_iou", e.val_mean_iou)?;
            d.set_item("seconds", e.seconds)?;
        }
        Epoch::Detect(e) => {
            d.set_item("epoch", e.epoch)?;
            d.set_item("train_loss", e.train_loss)?;
            let v = e.val.as_ref().map(|m| detect_metrics(py, m)).transpose()?;
            d.set_item("val", v)?;
            d.set_item("seconds", e.seconds)?;
        }
    }
    Ok(d)
}

/// Entrenamiento en segundo plano (ver `train_segmenter` y
/// `train_detector`). Se usa como
/// `Job`: `progress()`, `cancel()`, `done`, `wait(timeout)` y `result()`.
#[pyclass(frozen, module = "florast")]
struct TrainJob {
    state: Arc<Mutex<TrainState>>,
    task: Background<Trained>,
    _engine: Arc<CoreEngine>,
}

#[pymethods]
impl TrainJob {
    /// `stage`, `fraction` (0 a 1) y `epochs`: una entrada por época
    /// terminada, con `epoch`, `train_loss`, `seconds` y la validación
    /// (`val_mean_iou` al segmentar, `val` al detectar).
    fn progress<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        guard(|| {
            let s = self.state.lock().map_err(poisoned)?;
            let d = PyDict::new(py);
            d.set_item("stage", s.stage)?;
            d.set_item("fraction", s.done as f64 / s.total.max(1) as f64)?;
            let e = PyList::empty(py);
            for r in &s.epochs {
                e.append(epoch_dict(py, r)?)?;
            }
            d.set_item("epochs", e)?;
            Ok(d)
        })
    }

    /// Pide cancelar (se detiene antes del lote siguiente). El mejor modelo
    /// guardado hasta entonces queda en disco.
    fn cancel(&self) {
        self.task.cancel.cancel();
    }

    /// `True` si terminó (bien, con error o cancelado).
    #[getter]
    fn done(&self) -> bool {
        self.task.finished()
    }

    /// Espera hasta `timeout` segundos (o sin límite) con el GIL liberado.
    #[pyo3(signature = (timeout=None))]
    fn wait(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<bool> {
        guard(|| self.task.wait(py, timeout))
    }

    /// Espera y devuelve `classes`, `epoch` (la del modelo guardado),
    /// `epochs`, `chips` (`train`, `val`, `test`) y `test`: las métricas de
    /// cada clase en los chips de prueba, o `None` si no hay. El de un
    /// detector trae además `test_before`: lo mismo para el modelo de partida.
    /// El de `train_classifier` no tiene épocas; ver esa función.
    fn result<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        guard(|| {
            self.task.result(py, |r| {
                let d = PyDict::new(py);
                let r = match r {
                    Trained::Segment(r) => r,
                    Trained::Classify(r) => return classifier_dict(py, r),
                    Trained::Detect(r) => {
                        d.set_item("classes", PyList::new(py, &r.info.classes)?)?;
                        d.set_item("epoch", r.epoch)?;
                        let e = PyList::empty(py);
                        for x in &r.epochs {
                            e.append(epoch_dict(py, &Epoch::Detect(x.clone()))?)?;
                        }
                        d.set_item("epochs", e)?;
                        d.set_item("chips", chip_counts(py, r.chips)?)?;
                        for (k, m) in [("test_before", &r.test_before), ("test", &r.test)] {
                            let m = m.as_ref().map(|m| detect_metrics(py, m)).transpose()?;
                            d.set_item(k, m)?;
                        }
                        return Ok(d);
                    }
                };
                d.set_item("classes", PyList::new(py, &r.info.classes)?)?;
                d.set_item("epoch", r.epoch)?;
                let e = PyList::empty(py);
                for x in &r.epochs {
                    let one = epoch_dict(py, &Epoch::Segment(x.clone()))?;
                    if let Some(v) = &x.val {
                        one.set_item("val", class_metrics(py, &r.info.classes, v)?)?;
                    }
                    e.append(one)?;
                }
                d.set_item("epochs", e)?;
                d.set_item("chips", chip_counts(py, r.chips)?)?;
                match &r.test {
                    Some(t) => d.set_item("test", class_metrics(py, &r.info.classes, t)?)?,
                    None => d.set_item("test", py.None())?,
                }
                Ok(d)
            })
        })
    }

    fn __repr__(&self) -> String {
        format!("TrainJob(terminado={})", self.task.finished())
    }
}

/// Una imagen de `train_segmenter`: `(ráster, etiquetas)` o
/// `(ráster, etiquetas, "train" | "val" | "test")`.
#[derive(FromPyObject)]
enum TrainImage {
    Split(String, PathBuf, String),
    Auto(String, PathBuf),
}

impl TrainImage {
    fn parse(self) -> PyResult<florast_ml::FitImage> {
        let (raster, labels, split) = match self {
            TrainImage::Auto(r, l) => (r, l, None),
            TrainImage::Split(r, l, s) => {
                use florast_ml::Split::{Test, Train, Val};
                let sp = [Train, Val, Test]
                    .into_iter()
                    .find(|x| x.name() == s)
                    .ok_or_else(|| {
                        PyValueError::new_err(format!(
                            "división desconocida '{s}': use \"train\", \"val\" o \"test\""
                        ))
                    })?;
                (r, l, Some(sp))
            }
        };
        Ok(florast_ml::FitImage {
            raster,
            labels,
            split,
        })
    }
}

/// Entrena un modelo de segmentación (U-Net) con sus propias imágenes y
/// polígonos GeoJSON, en CPU y en Rust, y lo guarda en `output`
/// (`.safetensors`), listo para `segment`. Vuelve de inmediato con un
/// `TrainJob`.
///
/// `images`: lista de `(ráster, etiquetas)`; cada imagen se reparte por
/// bloques de `block` píxeles entre entrenamiento, validación y prueba. O
/// `(ráster, etiquetas, "train" | "val" | "test")` en todas, para decidirlo a
/// mano. `class_property` es el atributo con la clase; sin él hay una sola,
/// `"objeto"`. La clase 0 es siempre `"fondo"`.
///
/// Con `resnet=18` o `34` el encoder es una ResNet. `init` parte de un
/// modelo FloRast de la misma forma (ajuste fino) o, con `resnet`, de un
/// encoder preentrenado.
#[pyfunction]
#[pyo3(signature = (
    images, output, *, class_property=None, resnet=None, base=16, depth=3, init=None,
    chip=128, stride=None, block=None, val_fraction=0.2, test_fraction=0.2,
    keep_unlabeled=1.0, epochs=20, batch=4, lr=1e-3, class_weights=None, seed=0, engine=None
))]
#[allow(clippy::too_many_arguments)]
fn train_segmenter(
    py: Python<'_>,
    images: Vec<TrainImage>,
    output: PathBuf,
    class_property: Option<String>,
    resnet: Option<usize>,
    base: usize,
    depth: usize,
    init: Option<PathBuf>,
    chip: usize,
    stride: Option<usize>,
    block: Option<usize>,
    val_fraction: f64,
    test_fraction: f64,
    keep_unlabeled: f64,
    epochs: usize,
    batch: usize,
    lr: f64,
    class_weights: Option<Vec<f32>>,
    seed: u64,
    engine: Option<&Bound<'_, Engine>>,
) -> PyResult<TrainJob> {
    guard(|| {
        let images = images
            .into_iter()
            .map(TrainImage::parse)
            .collect::<PyResult<Vec<_>>>()?;
        let engine = match engine {
            Some(e) => Arc::clone(&e.get().inner),
            None => default_engine(py)?,
        };
        let opts = florast_ml::FitOptions {
            arch: match resnet {
                Some(n) => florast_ml::Arch::ResUNet(n),
                None => florast_ml::Arch::UNet { base, depth },
            },
            class_property,
            init,
            chip,
            stride: stride.unwrap_or((chip / 2).max(1)),
            block: block.unwrap_or(chip.saturating_mul(4)),
            val_fraction,
            test_fraction,
            keep_unlabeled,
            epochs,
            batch,
            lr,
            class_weights,
            seed,
        };
        spawn_training(engine, move |eng, cancel, report| {
            florast_ml::fit_segmenter(
                &images,
                &output,
                &opts,
                eng.io_handle(),
                eng.memory_budget(),
                cancel,
                report,
            )
            .map(Trained::Segment)
        })
    })
}

/// Lanza `fit` en su hilo y lleva la cuenta de su avance.
fn spawn_training(
    engine: Arc<CoreEngine>,
    fit: impl FnOnce(
        &CoreEngine,
        &CancelToken,
        &dyn Fn(florast_ml::FitProgress<'_>),
    ) -> Result<Trained, FloRastError>
    + Send
    + 'static,
) -> PyResult<TrainJob> {
    spawn_with_state(engine, move |eng, cancel, state| {
        fit(eng, cancel, &|p| {
            use florast_ml::FitProgress as P;
            let Ok(mut s) = state.lock() else { return };
            match p {
                P::Stage(n) => s.stage = n,
                P::Chips(d, t) => (s.done, s.total) = (d, t),
                P::Epoch(e) => s.epochs.push(Epoch::Segment(e.clone())),
                P::DetectorEpoch(e) => s.epochs.push(Epoch::Detect(e.clone())),
            }
        })
    })
}

/// Lanza `fit` en su hilo; `fit` anota su avance en el estado.
fn spawn_with_state(
    engine: Arc<CoreEngine>,
    fit: impl FnOnce(&CoreEngine, &CancelToken, &Mutex<TrainState>) -> Result<Trained, FloRastError>
    + Send
    + 'static,
) -> PyResult<TrainJob> {
    let state = Arc::new(Mutex::new(TrainState::default()));
    let (st, eng) = (Arc::clone(&state), Arc::clone(&engine));
    let task = Background::spawn("florast-train", move |cancel| fit(&eng, cancel, &st))?;
    Ok(TrainJob {
        state,
        task,
        _engine: engine,
    })
}

/// Un índice de `train_classifier`: un par de bandas o `"exg"`.
#[derive(FromPyObject)]
enum PixelIndex {
    Pair(usize, usize),
    Name(String),
}

impl PixelIndex {
    fn parse(self) -> PyResult<florast_ml::Feature> {
        match self {
            PixelIndex::Name(n) if n == "exg" => Ok(florast_ml::Feature::ExcessGreen {
                red: 0,
                green: 1,
                blue: 2,
            }),
            PixelIndex::Name(n) => Err(PyValueError::new_err(format!(
                "índice desconocido '{n}': use un par de bandas, como (4, 3), o \"exg\""
            ))),
            PixelIndex::Pair(a, b) => match (a.checked_sub(1), b.checked_sub(1)) {
                (Some(a), Some(b)) => Ok(florast_ml::Feature::Index { a, b }),
                _ => Err(PyValueError::new_err("las bandas se cuentan desde 1")),
            },
        }
    }
}

/// Modelo de `train_classifier`: las opciones del otro modelo son un error.
#[allow(clippy::too_many_arguments)]
fn classic_model(
    model: &str,
    trees: Option<usize>,
    max_depth: Option<usize>,
    min_leaf: Option<usize>,
    kernel: Option<&str>,
    c: Option<f64>,
    gamma: Option<f64>,
    class_weights: Option<Vec<f32>>,
    seed: u64,
) -> PyResult<florast_ml::ClassicModel> {
    let bad = |m: String| Err(PyValueError::new_err(m));
    let foreign = |given: &[(&str, bool)]| {
        let names: Vec<&str> = given.iter().filter(|g| g.1).map(|g| g.0).collect();
        (!names.is_empty()).then(|| {
            let names = names.join(", ");
            PyValueError::new_err(format!("model=\"{model}\" no usa: {names}"))
        })
    };
    match model {
        florast_ml::RANDOM_FOREST => {
            let given = [
                ("kernel", kernel.is_some()),
                ("c", c.is_some()),
                ("gamma", gamma.is_some()),
            ];
            if let Some(e) = foreign(&given) {
                return Err(e);
            }
            Ok(florast_ml::ClassicModel::Forest(
                florast_ml::ForestOptions {
                    trees: trees.unwrap_or(100),
                    max_depth,
                    min_leaf: min_leaf.unwrap_or(1),
                    class_weights,
                    seed,
                },
            ))
        }
        florast_ml::SVM => {
            let given = [
                ("trees", trees.is_some()),
                ("max_depth", max_depth.is_some()),
                ("min_leaf", min_leaf.is_some()),
            ];
            if let Some(e) = foreign(&given) {
                return Err(e);
            }
            let rbf = match kernel.unwrap_or("rbf") {
                "rbf" => true,
                "linear" if gamma.is_some() => {
                    return bad("kernel=\"linear\" no usa `gamma`".into());
                }
                "linear" => false,
                k => return bad(format!("kernel='{k}': use \"rbf\" o \"linear\"")),
            };
            Ok(florast_ml::ClassicModel::Svm(florast_ml::SvmOptions {
                rbf,
                c: c.unwrap_or(1.0),
                gamma,
                tolerance: 1e-3,
                class_weights,
            }))
        }
        m => bad(format!(
            "modelo desconocido '{m}': use \"random_forest\" o \"svm\""
        )),
    }
}

/// Entrena un clasificador de píxeles con sus propias
/// imágenes y polígonos GeoJSON, y lo guarda en `output` (`.safetensors`),
/// listo para `segment`. Vuelve de inmediato con un `TrainJob`.
///
/// `images` y `class_property` son como en `train_segmenter`. Con
/// `unlabeled="ignore"` lo que ningún polígono cubre no se usa: bastan unas
/// muestras de cada clase. Con `"background"` es la clase `"fondo"`, y hay
/// que etiquetar zonas completas.
///
/// Cada píxel se describe con sus bandas y, si se piden, con `indices`
/// (`(4, 3)` = `(b4 − b3) / (b4 + b3)`, bandas desde 1; `"exg"` = exceso de
/// verde con las bandas 1, 2 y 3 en rojo, verde y azul) y con la media y la
/// desviación en un cuadrado de cada radio de `texture_radius`.
///
/// `model="random_forest"` usa `trees` (100), `max_depth` y `min_leaf` (1).
/// `model="svm"` usa `kernel` (`"rbf"` o `"linear"`), `c` (1) y `gamma` (1 /
/// número de variables); sus probabilidades se ajustan con la validación, así
/// que `val_fraction` vale 0.2 si no se indica (0 en el bosque).
/// `samples_per_class` es 5000, o 2000 con RBF, cuyo costo crece con el
/// cuadrado.
///
/// `result()` trae `classes`, `samples` (píxeles usados y disponibles de cada
/// clase), `importance` de cada variable (vacía en la SVM), `val` y `test` (métricas por
/// clase en todos los píxeles etiquetados), `block` y `warnings`.
/// `progress()["fraction"]` es el avance de la etapa en curso.
#[pyfunction]
#[pyo3(signature = (
    images, output, *, model="random_forest", class_property=None, unlabeled="ignore",
    indices=None, texture_radius=None, samples_per_class=None, class_weights=None,
    trees=None, max_depth=None, min_leaf=None, kernel=None, c=None, gamma=None, block=None,
    val_fraction=None, test_fraction=0.2, seed=0, engine=None
))]
#[allow(clippy::too_many_arguments)]
fn train_classifier(
    py: Python<'_>,
    images: Vec<TrainImage>,
    output: PathBuf,
    model: &str,
    class_property: Option<String>,
    unlabeled: &str,
    indices: Option<Vec<PixelIndex>>,
    texture_radius: Option<Vec<usize>>,
    samples_per_class: Option<usize>,
    class_weights: Option<Vec<f32>>,
    trees: Option<usize>,
    max_depth: Option<usize>,
    min_leaf: Option<usize>,
    kernel: Option<&str>,
    c: Option<f64>,
    gamma: Option<f64>,
    block: Option<usize>,
    val_fraction: Option<f64>,
    test_fraction: f64,
    seed: u64,
    engine: Option<&Bound<'_, Engine>>,
) -> PyResult<TrainJob> {
    guard(|| {
        let model = classic_model(
            model,
            trees,
            max_depth,
            min_leaf,
            kernel,
            c,
            gamma,
            class_weights,
            seed,
        )?;
        let (samples, val) = match &model {
            florast_ml::ClassicModel::Forest(_) => (5000, 0.0),
            florast_ml::ClassicModel::Svm(s) => (if s.rbf { 2000 } else { 5000 }, 0.2),
        };
        let unlabeled = match unlabeled {
            "ignore" => florast_ml::Unlabeled::Ignore,
            "background" => florast_ml::Unlabeled::Background,
            u => {
                return Err(PyValueError::new_err(format!(
                    "unlabeled='{u}': use \"ignore\" o \"background\""
                )));
            }
        };
        let images = images
            .into_iter()
            .map(TrainImage::parse)
            .collect::<PyResult<Vec<_>>>()?;
        let opts = florast_ml::ClassifierOptions {
            model,
            seed,
            class_property,
            unlabeled,
            extra: indices
                .unwrap_or_default()
                .into_iter()
                .map(PixelIndex::parse)
                .collect::<PyResult<Vec<_>>>()?,
            radii: texture_radius.unwrap_or_default(),
            samples_per_class: samples_per_class.unwrap_or(samples),
            block,
            val_fraction: val_fraction.unwrap_or(val),
            test_fraction,
        };
        let engine = match engine {
            Some(e) => Arc::clone(&e.get().inner),
            None => default_engine(py)?,
        };
        spawn_with_state(engine, move |eng, cancel, state| {
            let r = florast_ml::FitResources {
                io: eng.io_handle(),
                compute: eng.compute(),
                threads: eng.compute_threads(),
                budget: eng.memory_budget(),
                cancel,
            };
            florast_ml::fit_classifier(&images, &output, &opts, &r, &|stage, done, total| {
                if let Ok(mut s) = state.lock() {
                    (s.stage, s.done, s.total) = (stage, done, total);
                }
            })
            .map(Trained::Classify)
        })
    })
}

/// Entrena un detector de objetos con sus propias fotos RGB de 8 bits y
/// polígonos GeoJSON (se usa el rectángulo que encierra cada uno), en CPU y
/// en Rust, y lo guarda en `output` (`.safetensors`), listo para
/// `detect_objects`. Vuelve de inmediato con un `TrainJob`.
///
/// Parte de `init`: los pesos de DeepForest u otro detector de FloRast.
/// Ajusta la parte que ubica y clasifica; la red que extrae los rasgos queda
/// fija. `images`, `class_property` y la división son como en
/// `train_segmenter`. `iou` es desde cuándo una detección cuenta como acierto
/// al medir.
#[pyfunction]
#[pyo3(signature = (
    images, output, init, *, class_property=None, chip=400, stride=None, block=None,
    val_fraction=0.2, test_fraction=0.2, keep_unlabeled=1.0, min_size=800, epochs=10,
    lr=1e-4, iou=0.5, seed=0, engine=None
))]
#[allow(clippy::too_many_arguments)]
fn train_detector(
    py: Python<'_>,
    images: Vec<TrainImage>,
    output: PathBuf,
    init: PathBuf,
    class_property: Option<String>,
    chip: usize,
    stride: Option<usize>,
    block: Option<usize>,
    val_fraction: f64,
    test_fraction: f64,
    keep_unlabeled: f64,
    min_size: usize,
    epochs: usize,
    lr: f64,
    iou: f32,
    seed: u64,
    engine: Option<&Bound<'_, Engine>>,
) -> PyResult<TrainJob> {
    guard(|| {
        let images = images
            .into_iter()
            .map(TrainImage::parse)
            .collect::<PyResult<Vec<_>>>()?;
        let engine = match engine {
            Some(e) => Arc::clone(&e.get().inner),
            None => default_engine(py)?,
        };
        let opts = florast_ml::DetectorOptions {
            init,
            class_property,
            chip,
            stride: stride.unwrap_or((chip / 2).max(1)),
            block: block.unwrap_or(chip.saturating_mul(2)),
            val_fraction,
            test_fraction,
            keep_unlabeled,
            min_size,
            epochs,
            lr,
            iou,
            seed,
        };
        spawn_training(engine, move |eng, cancel, report| {
            florast_ml::fit_detector(
                &images,
                &output,
                &opts,
                eng.io_handle(),
                eng.memory_budget(),
                cancel,
                report,
            )
            .map(Trained::Detect)
        })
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
    m.add_class::<DetectJob>()?;
    m.add_class::<TrainJob>()?;
    m.add_class::<view::RasterView>()?;
    m.add_function(wrap_pyfunction!(train_segmenter, m)?)?;
    m.add_function(wrap_pyfunction!(train_detector, m)?)?;
    m.add_function(wrap_pyfunction!(train_classifier, m)?)?;
    m.add_function(wrap_pyfunction!(segment, m)?)?;
    m.add_function(wrap_pyfunction!(detect_trees, m)?)?;
    m.add_function(wrap_pyfunction!(model_info, m)?)?;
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
