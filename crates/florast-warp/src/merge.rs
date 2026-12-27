// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Mosaico de archivos: varios GeoTIFF/COG → un COG, con memoria acotada.
//!
//! Los archivos pueden tener distinto CRS, resolución, origen y valor sin
//! dato; cada uno se ve a través de un [`Warp`] en la grilla de salida. Cada
//! bloque de salida lee solo las ventanas de los archivos que lo tocan, una
//! a una: la memoria depende del tamaño de bloque, no del número de archivos
//! ni del tamaño del mosaico. Lo único que crece con los archivos son sus
//! cabeceras, que se reservan en el presupuesto.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use florast_core::{
    Affine, BlockSource, Crs, DType, FloRastError, MapJob, Prepare, RasterSpec, Result,
};
use florast_io::{CogOptions, CogSource, CogWriter, IoStats, StoreOptions};
use futures::StreamExt;

use crate::crs::CrsTransform;
use crate::grid::{Grid, LonLatBox, project_bounds};
use crate::mosaic::{Mosaic, Rule};
use crate::warp::{Resampling, Warp, WarpOptions};

/// Pedido de mosaico.
#[derive(Debug, Clone)]
pub struct MosaicRequest {
    /// Archivos (ruta local o `http(s)://`), en orden de prioridad.
    pub inputs: Vec<String>,
    /// COG de salida.
    pub output: PathBuf,
    /// Qué queda donde hay varios.
    pub rule: Rule,
    /// Remuestreo para los que no calzan con la grilla de salida.
    pub resampling: Resampling,
    /// CRS de salida (`None`: el del primer archivo).
    pub epsg: Option<u32>,
    /// Resolución en unidades del CRS de salida (`None`: la del primero).
    pub resolution: Option<f64>,
    /// Recorte en longitud/latitud (`None`: la unión de todos).
    pub bbox: Option<[f64; 4]>,
    /// Sin dato de la salida y de los archivos que no lo declaran.
    pub nodata: Option<f64>,
    /// Escritura.
    pub cog: CogOptions,
}

impl MosaicRequest {
    /// Pedido con los valores por defecto.
    pub fn new(inputs: Vec<String>, output: impl Into<PathBuf>) -> Self {
        Self {
            inputs,
            output: output.into(),
            rule: Rule::First,
            resampling: Resampling::Nearest,
            epsg: None,
            resolution: None,
            bbox: None,
            nodata: None,
            cog: CogOptions::default(),
        }
    }
}

/// Lo que averiguó la preparación.
#[derive(Debug, Default)]
pub struct MosaicReport {
    /// Archivos pedidos.
    pub inputs: usize,
    /// Archivos que tocan la salida.
    pub used: usize,
    /// CRS de salida.
    pub epsg: Option<u32>,
    /// Columnas y filas de la salida.
    pub size: (usize, usize),
    /// Tamaño de píxel.
    pub pixel: (f64, f64),
    /// Sin dato de la salida.
    pub nodata: Option<f64>,
    /// Contadores de E/S, uno por archivo.
    pub io: Vec<Arc<IoStats>>,
    /// Avisos.
    pub warnings: Vec<String>,
}

impl MosaicReport {
    /// Bytes leídos y pedidos hechos hasta ahora.
    pub fn io_totals(&self) -> (u64, u64) {
        (
            self.io.iter().map(|s| s.bytes()).sum(),
            self.io.iter().map(|s| s.requests()).sum(),
        )
    }
}

fn invalid(msg: impl Into<String>) -> FloRastError {
    FloRastError::InvalidInput(msg.into())
}

/// `true` si `v` se puede guardar sin cambio en un píxel de tipo `t`.
fn representable(v: f64, t: DType) -> bool {
    let int = |lo: f64, hi: f64| v.fract() == 0.0 && v >= lo && v <= hi;
    match t {
        DType::U8 => int(0.0, f64::from(u8::MAX)),
        DType::U16 => int(0.0, f64::from(u16::MAX)),
        DType::I16 => int(f64::from(i16::MIN), f64::from(i16::MAX)),
        DType::U32 => int(0.0, f64::from(u32::MAX)),
        DType::I32 => int(f64::from(i32::MIN), f64::from(i32::MAX)),
        DType::F32 | DType::F64 => true,
    }
}

/// `[xmin, ymin, xmax, ymax]` de un ráster orientado al norte.
fn bounds_of(s: &RasterSpec) -> [f64; 4] {
    let t = s.transform.0;
    let x1 = t[0] + s.width as f64 * t[1];
    let y1 = t[3] + s.height as f64 * t[5];
    [t[0].min(x1), t[3].min(y1), t[0].max(x1), t[3].max(y1)]
}

/// Grilla de píxel `(rx, ry)` que cubre `b` y cuyas líneas pasan por
/// `(ax, ay)`. La tolerancia evita una fila o columna de más por redondeo.
fn snapped(b: [f64; 4], (rx, ry): (f64, f64), (ax, ay): (f64, f64), crs: Crs) -> Result<Grid> {
    const TOL: f64 = 1e-4;
    let c0 = ((b[0] - ax) / rx + TOL).floor();
    let c1 = ((b[2] - ax) / rx - TOL).ceil();
    let r0 = ((ay - b[3]) / ry + TOL).floor();
    let r1 = ((ay - b[1]) / ry - TOL).ceil();
    let (w, h) = ((c1 - c0).max(1.0), (r1 - r0).max(1.0));
    let max = f64::from(u32::MAX);
    if !(w <= max && h <= max) {
        return Err(invalid(format!(
            "la salida tendría {w:.0}×{h:.0} píxeles: revise la resolución y que todos los \
             archivos sean de la misma región"
        )));
    }
    Ok(Grid {
        width: w as usize,
        height: h as usize,
        transform: Affine::north_up(ax + c0 * rx, ay - r0 * ry, rx, ry),
        crs,
    })
}

/// Grilla de salida: la del primer archivo extendida (mismas líneas de
/// píxel, así los archivos que calzan se copian exactos) o, si cambia el CRS
/// o la resolución, una alineada a múltiplos de la resolución.
fn output_grid(req: &MosaicRequest, specs: &[&RasterSpec]) -> Result<Grid> {
    let first = *specs
        .first()
        .ok_or_else(|| invalid("mosaico sin archivos"))?;
    if let Some(r) = req.resolution
        && !(r.is_finite() && r > 0.0)
    {
        return Err(invalid(format!("resolución {r} no válida")));
    }
    let crs = req.epsg.map_or(first.crs, Crs::Epsg);
    let in_crs = |s: &RasterSpec| -> Result<[f64; 4]> {
        let t = CrsTransform::new(s.crs, crs)?;
        if t.is_identity() {
            return Ok(bounds_of(s));
        }
        project_bounds(&t, bounds_of(s)).ok_or_else(|| {
            invalid(format!(
                "un archivo en {:?} no se puede llevar a {crs:?}",
                s.crs
            ))
        })
    };
    let t = first.transform.0;
    let own = (t[1].abs(), t[5].abs());
    let res = match req.resolution {
        Some(r) => (r, r),
        None if crs == first.crs => own,
        // Píxel cuadrado que conserva la diagonal, como `gdalwarp`.
        None => {
            let b = in_crs(first)?;
            let r =
                (b[2] - b[0]).hypot(b[3] - b[1]) / (first.width as f64).hypot(first.height as f64);
            (r, r)
        }
    };
    let anchor = if crs == first.crs && res == own {
        (t[0], t[3])
    } else {
        (0.0, 0.0)
    };
    let area = match req.bbox {
        Some([west, south, east, north]) => LonLatBox {
            west,
            south,
            east,
            north,
        }
        .bounds_in(crs)?,
        None => {
            let mut u = in_crs(first)?;
            for s in specs {
                let b = in_crs(s)?;
                u = [
                    u[0].min(b[0]),
                    u[1].min(b[1]),
                    u[2].max(b[2]),
                    u[3].max(b[3]),
                ];
            }
            u
        }
    };
    snapped(area, res, anchor, crs)
}

/// `true` si ambas rutas son el mismo archivo existente.
pub fn is_same_file(output: &Path, input: &Path) -> bool {
    match (std::fs::canonicalize(output), std::fs::canonicalize(input)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Comprueba que los archivos se puedan combinar.
fn check_compatible(sources: &[CogSource], first: &CogSource) -> Result<()> {
    let like = first.spec();
    for s in sources {
        let o = s.spec();
        // Lo que entrega el lector cuando el archivo no trae georreferencia.
        if o.crs == Crs::Unknown && o.transform == Affine([0.0, 1.0, 0.0, 0.0, 0.0, -1.0]) {
            return Err(invalid(format!("'{}' no tiene georreferencia", s.url())));
        }
        if o.bands != like.bands || o.dtype != like.dtype {
            return Err(invalid(format!(
                "'{}' tiene {} bandas {:?} y '{}' tiene {} bandas {:?}: un mosaico necesita el \
                 mismo número de bandas y tipo de dato",
                s.url(),
                o.bands,
                o.dtype,
                first.url(),
                like.bands,
                like.dtype
            )));
        }
        if o.scale_offset != like.scale_offset {
            return Err(invalid(format!(
                "'{}' y '{}' tienen distinta escala o desplazamiento: sus valores no son \
                 comparables",
                s.url(),
                first.url()
            )));
        }
    }
    Ok(())
}

/// Arma el trabajo. Pensada para `Engine::spawn_prepared`.
pub fn prepare(
    req: &MosaicRequest,
    p: &mut Prepare<'_>,
    report: &Arc<Mutex<MosaicReport>>,
) -> Result<MapJob> {
    let rep = |f: &mut dyn FnMut(&mut MosaicReport)| {
        if let Ok(mut r) = report.lock() {
            f(&mut r);
        }
    };
    if let Some(i) = req
        .inputs
        .iter()
        .find(|i| is_same_file(&req.output, Path::new(i)))
    {
        return Err(invalid(format!(
            "la salida es también un archivo de entrada ('{i}'): elija otro nombre"
        )));
    }

    // 1. Cabeceras, en paralelo, conservando el orden de prioridad.
    p.stage("apertura de archivos");
    let urls = req.inputs.clone();
    let store = StoreOptions::default();
    let sources: Vec<CogSource> = p.block_on(async move {
        let mut st = futures::stream::iter(urls)
            .map(|u| {
                let store = store.clone();
                async move { CogSource::open(&u, &store).await }
            })
            .buffered(32);
        let mut out = Vec::new();
        while let Some(r) = st.next().await {
            out.push(r?);
        }
        Ok(out)
    })?;
    let first = sources
        .first()
        .ok_or_else(|| invalid("mosaico sin archivos"))?;
    let meta: u64 = sources.iter().map(CogSource::metadata_bytes).sum();
    let memory = p
        .memory_budget()
        .try_reserve(meta)
        .ok_or_else(|| FloRastError::OutOfMemory {
            needed: meta,
            context: format!(
                "las cabeceras de {} archivos. Aumente el límite de memoria o haga el mosaico \
                 por partes",
                sources.len()
            ),
        })?;

    // 2. Coherencia y sin dato. La salida siempre declara uno: sin él no se
    //    distingue un hueco de un valor.
    p.stage("planificación");
    check_compatible(&sources, first)?;
    let dtype = first.spec().dtype;
    if let Some(v) = req.nodata
        && !representable(v, dtype)
    {
        return Err(invalid(format!(
            "nodata {v} no cabe en el tipo {dtype:?} de los archivos"
        )));
    }
    let declared = |s: &CogSource| s.spec().nodata.filter(|v| representable(*v, dtype));
    let nodata = req
        .nodata
        .or_else(|| sources.iter().find_map(declared))
        .unwrap_or(if dtype.is_float() { f64::NAN } else { 0.0 });

    // 3. Grilla y fuentes.
    let specs: Vec<&RasterSpec> = sources.iter().map(|s| s.spec()).collect();
    let grid = output_grid(req, &specs)?;
    rep(&mut |r| {
        r.inputs = sources.len();
        r.epsg = match grid.crs {
            Crs::Epsg(c) => Some(c),
            Crs::Unknown => None,
        };
        r.size = (grid.width, grid.height);
        r.pixel = (grid.transform.0[1], grid.transform.0[5].abs());
        r.nodata = Some(nodata);
        if r.epsg.is_none() {
            r.warnings.push(
                "los archivos no declaran CRS: se usaron sus coordenadas tal como están".into(),
            );
        }
    });
    let mut members: Vec<Arc<dyn BlockSource>> = Vec::new();
    for s in sources {
        let alpha = s.alpha_band();
        let own = declared(&s).or(req.nodata);
        if s.has_internal_mask() && alpha.is_none() && own.is_none() {
            rep(&mut |r| {
                r.warnings.push(format!(
                    "'{}' trae una máscara interna que FloRast no aplica: sus bordes pueden \
                     tapar a otros archivos. Si son negros, use nodata=0",
                    s.url()
                ));
            });
        }
        let stats = Arc::clone(s.io_stats());
        let w = Warp::with_options(
            Arc::new(s.with_nodata(own)),
            &grid,
            WarpOptions {
                resampling: req.resampling,
                nodata: Some(nodata),
                alpha,
            },
        )?;
        if w.footprint().is_some() {
            rep(&mut |r| {
                r.used += 1;
                r.io.push(Arc::clone(&stats));
            });
            members.push(Arc::new(w));
        }
    }
    if members.is_empty() {
        return Err(invalid("ningún archivo toca la región pedida"));
    }
    let mosaic = Mosaic::new(members)?
        .with_rule(req.rule)
        .with_memory(memory);
    let sink = CogWriter::create(&req.output, mosaic.spec().clone(), req.cog)?;
    MapJob::copy(Arc::new(mosaic), Box::new(sink))
}
