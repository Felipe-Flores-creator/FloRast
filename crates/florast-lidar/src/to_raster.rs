// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Trabajo "nubes de puntos → COG".

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use florast_core::{
    Affine, BlockData, BlockSource, CancelToken, ChunkGrid, Crs, DType, Element, Fetched,
    FloRastError, MapJob, Prepare, RasterSpec, ReadCost, ReadPlan, Reservation, Result, SourceCtx,
    Window, fill_block,
};
use florast_io::{CogOptions, CogWriter};
use futures::FutureExt;
use futures::future::BoxFuture;

use crate::crs::epsg_of;
use crate::reader::{PointFile, PointView, metadata_bytes};
use crate::spill::{PointIndex, READ_BUFFER, SpillWriter};

/// Clases ASPRS de ruido (7: bajo, 18: alto), excluidas si no se piden clases.
pub const NOISE_CLASSES: [u8; 2] = [7, 18];

/// Cómo se resumen los puntos de cada celda.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointStat {
    /// Mayor valor (modelo de superficie).
    Max,
    /// Menor valor.
    Min,
    /// Media.
    Mean,
    /// Número de puntos.
    Count,
    /// Puntos por unidad de superficie del CRS.
    Density,
}

impl PointStat {
    /// Desde su nombre.
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s.trim().to_ascii_lowercase().as_str() {
            "max" => Self::Max,
            "min" => Self::Min,
            "mean" => Self::Mean,
            "count" => Self::Count,
            "density" => Self::Density,
            o => {
                return Err(invalid(format!(
                    "estadística '{o}' desconocida: use max, min, mean, count o density"
                )));
            }
        })
    }

    /// Memoria por celda además de la salida.
    fn scratch(self) -> usize {
        match self {
            Self::Mean => 12,
            Self::Density => 4,
            _ => 0,
        }
    }

    fn dtype(self) -> DType {
        if self == Self::Count {
            DType::U32
        } else {
            DType::F32
        }
    }
}

/// Valor de cada punto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Attribute {
    /// Altura.
    Z,
    /// Intensidad del retorno.
    Intensity,
}

impl Attribute {
    /// Desde su nombre.
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "z" => Ok(Self::Z),
            "intensity" => Ok(Self::Intensity),
            o => Err(invalid(format!(
                "atributo '{o}' desconocido: use z o intensity"
            ))),
        }
    }
}

/// Retornos que se usan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Returns {
    /// Todos.
    All,
    /// El primero de cada pulso.
    First,
    /// El último de cada pulso.
    Last,
}

impl Returns {
    /// Desde su nombre.
    pub fn parse(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "all" => Ok(Self::All),
            "first" => Ok(Self::First),
            "last" => Ok(Self::Last),
            o => Err(invalid(format!(
                "retornos '{o}' desconocidos: use all, first o last"
            ))),
        }
    }

    fn keeps(self, p: &PointView) -> bool {
        match self {
            Self::All => true,
            Self::First => p.return_number <= 1,
            Self::Last => p.return_number >= p.returns,
        }
    }
}

/// Pedido.
#[derive(Debug, Clone)]
pub struct LidarRequest {
    /// Archivos LAS/LAZ locales, todos en el mismo CRS.
    pub inputs: Vec<PathBuf>,
    /// COG de salida.
    pub output: PathBuf,
    /// Lado de la celda, en unidades del CRS.
    pub resolution: f64,
    /// Resumen por celda.
    pub statistic: PointStat,
    /// Valor de cada punto.
    pub attribute: Attribute,
    /// Clases que se usan (`None`: todas menos el ruido).
    pub classes: Option<Vec<u8>>,
    /// Retornos que se usan.
    pub returns: Returns,
    /// CRS de los archivos, si no lo declaran (o para corregirlo).
    pub epsg: Option<u32>,
    /// Recorte `[xmin, ymin, xmax, ymax]` en el CRS de los archivos.
    pub bounds: Option<[f64; 4]>,
    /// Escritura.
    pub cog: CogOptions,
}

impl LidarRequest {
    /// Pedido con los valores por defecto: máximo de altura.
    pub fn new(inputs: Vec<PathBuf>, output: impl Into<PathBuf>, resolution: f64) -> Self {
        Self {
            inputs,
            output: output.into(),
            resolution,
            statistic: PointStat::Max,
            attribute: Attribute::Z,
            classes: None,
            returns: Returns::All,
            epsg: None,
            bounds: None,
            cog: CogOptions::default(),
        }
    }
}

/// Lo que averiguó la preparación.
#[derive(Debug, Default, Clone)]
pub struct LidarReport {
    /// Puntos leídos.
    pub points_read: u64,
    /// Puntos que pasaron los filtros y caen en la salida.
    pub points_used: u64,
    /// Puntos leídos por clase (clase, cantidad).
    pub classes: Vec<(u8, u64)>,
    /// CRS de salida.
    pub epsg: Option<u32>,
    /// Columnas y filas.
    pub size: (usize, usize),
    /// Bytes del índice temporal en disco.
    pub temp_bytes: u64,
    /// Avisos.
    pub warnings: Vec<String>,
}

fn invalid(msg: impl Into<String>) -> FloRastError {
    FloRastError::InvalidInput(msg.into())
}

/// Grilla de celdas alineada a múltiplos de la resolución.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Cells {
    x0: f64,
    y1: f64,
    res: f64,
    width: usize,
    height: usize,
}

impl Cells {
    /// Celdas que cubren `[xmin, ymin, xmax, ymax]`. Si `closed`, también los
    /// puntos que caen justo en el borde derecho o inferior.
    fn covering(b: [f64; 4], res: f64, closed: bool) -> Result<Self> {
        let x0 = (b[0] / res).floor() * res;
        let y1 = (b[3] / res).ceil() * res;
        let n = |d: f64| {
            let v = d / res;
            if closed { v.floor() + 1.0 } else { v.ceil() }.max(1.0)
        };
        let (w, h) = (n(b[2] - x0), n(y1 - b[1]));
        let max = f64::from(u32::MAX);
        if !(w <= max && h <= max) {
            return Err(invalid(format!(
                "la salida tendría {w:.0}×{h:.0} celdas: revise la resolución (en unidades del \
                 CRS: metros en UTM, grados en lon/lat) y que los archivos sean de la misma zona"
            )));
        }
        Ok(Self {
            x0,
            y1,
            res,
            width: w as usize,
            height: h as usize,
        })
    }

    /// Celda de un punto. Un punto en el límite entre dos celdas va a la de
    /// la derecha y a la de abajo.
    fn cell(&self, x: f64, y: f64) -> Option<(usize, usize)> {
        let c = ((x - self.x0) / self.res).floor();
        let r = ((self.y1 - y) / self.res).floor();
        (c >= 0.0 && r >= 0.0 && c < self.width as f64 && r < self.height as f64)
            .then_some((c as usize, r as usize))
    }
}

/// Reserva memoria o explica qué no cupo.
fn reserve(p: &Prepare<'_>, bytes: u64, what: &str) -> Result<Reservation> {
    let b = p.memory_budget();
    b.try_reserve(bytes)
        .ok_or_else(|| FloRastError::OutOfMemory {
            needed: bytes,
            context: format!(
                "{what} (límite {:.0} MiB). Aumente el límite de memoria",
                b.limit() as f64 / 1048576.0
            ),
        })
}

/// Lo que se averigua de las cabeceras.
struct Survey {
    files: Vec<PathBuf>,
    points: u64,
    bounds: [f64; 4],
    crs: Crs,
}

fn survey(req: &LidarRequest, p: &Prepare<'_>, warnings: &mut Vec<String>) -> Result<Survey> {
    let mut s = Survey {
        files: Vec::new(),
        points: 0,
        bounds: [f64::MAX, f64::MAX, f64::MIN, f64::MIN],
        crs: Crs::Unknown,
    };
    let mut found: Option<(Option<u32>, &Path)> = None;
    for path in &req.inputs {
        p.cancel_token().check()?;
        let _m = reserve(p, metadata_bytes(path)?, "las cabeceras de un archivo LAS")?;
        let f = PointFile::open(path, 0)?;
        let h = f.header();
        let n = h.number_of_points();
        if n == 0 {
            warnings.push(format!("'{}' no tiene puntos", path.display()));
            continue;
        }
        let b = h.bounds();
        let b = [b.min.x, b.min.y, b.max.x, b.max.y];
        if !b.iter().all(|v| v.is_finite()) || b[0] > b[2] || b[1] > b[3] {
            return Err(FloRastError::CorruptFile {
                url: path.display().to_string(),
                detail: format!("extensión declarada no válida: {b:?}"),
            });
        }
        let code = epsg_of(h);
        match found {
            Some((c, other)) if c != code && req.epsg.is_none() => {
                let name = |c: Option<u32>| c.map_or("sin CRS".into(), |c| format!("EPSG:{c}"));
                return Err(invalid(format!(
                    "'{}' está en {} y '{}' en {}: todos los archivos deben estar en el mismo \
                     CRS (si en realidad lo están, indíquelo con epsg)",
                    other.display(),
                    name(c),
                    path.display(),
                    name(code)
                )));
            }
            Some(_) => {}
            None => found = Some((code, path)),
        }
        s.bounds = [
            s.bounds[0].min(b[0]),
            s.bounds[1].min(b[1]),
            s.bounds[2].max(b[2]),
            s.bounds[3].max(b[3]),
        ];
        s.points = s.points.saturating_add(n);
        s.files.push(path.clone());
    }
    let (code, _) = found.ok_or_else(|| invalid("ningún archivo tiene puntos"))?;
    s.crs = match req.epsg.or(code) {
        Some(c) => Crs::Epsg(c),
        None => {
            warnings.push(
                "los archivos no declaran un CRS con código EPSG: la salida queda sin CRS \
                 (indíquelo con epsg)"
                    .into(),
            );
            Crs::Unknown
        }
    };
    Ok(s)
}

/// Ruta del índice temporal, junto a la salida y con el patrón de nombres de
/// los demás temporales de FloRast.
fn index_path(output: &Path) -> Result<PathBuf> {
    let name = output
        .file_name()
        .ok_or_else(|| invalid(format!("ruta de salida sin nombre: {}", output.display())))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let out = std::path::absolute(output).map_err(|e| FloRastError::io(output, e))?;
    Ok(out.with_file_name(format!(
        ".{}.florast-tmp-{}-{nanos}-puntos",
        name.to_string_lossy(),
        std::process::id()
    )))
}

const MIB: u64 = 1 << 20;

/// Arma el trabajo: lee los puntos al índice temporal y deja el cálculo por
/// bloques al motor. Pensada para `Engine::spawn_prepared`.
pub fn prepare(
    req: &LidarRequest,
    p: &mut Prepare<'_>,
    report: &Arc<Mutex<LidarReport>>,
) -> Result<MapJob> {
    let rep = |f: &mut dyn FnMut(&mut LidarReport)| {
        if let Ok(mut r) = report.lock() {
            f(&mut r);
        }
    };
    let res = req.resolution;
    if !(res.is_finite() && res > 0.0) {
        return Err(invalid(format!("resolución {res} no válida")));
    }
    if let Some(b) = req.bounds
        && !(b.iter().all(|v| v.is_finite()) && b[0] < b[2] && b[1] < b[3])
    {
        return Err(invalid(format!(
            "bounds {b:?} no válido: se espera (xmin, ymin, xmax, ymax)"
        )));
    }

    // 1. Cabeceras y grilla.
    p.stage("apertura de archivos");
    let mut warnings = Vec::new();
    let s = survey(req, p, &mut warnings)?;
    let cells = match req.bounds {
        Some(b) => Cells::covering(b, res, false)?,
        None => Cells::covering(s.bounds, res, true)?,
    };
    let spec = RasterSpec::new(
        cells.width,
        cells.height,
        1,
        req.statistic.dtype(),
        Affine::north_up(cells.x0, cells.y1, res, res),
        s.crs,
    )?
    .with_nodata((req.statistic.dtype() == DType::F32).then_some(f64::NAN));
    rep(&mut |r| {
        r.size = (cells.width, cells.height);
        r.epsg = match s.crs {
            Crs::Epsg(c) => Some(c),
            Crs::Unknown => None,
        };
        r.warnings.clone_from(&warnings);
    });
    // Falla ya si no se puede escribir la salida, antes de leer puntos.
    let sink = CogWriter::create(&req.output, spec.clone(), req.cog)?;
    let grid = ChunkGrid::new(
        cells.width,
        cells.height,
        req.cog.tile_size,
        req.cog.tile_size,
    )?;

    // 2. Puntos → índice en disco.
    let limit = p.memory_budget().limit();
    let budget = Arc::clone(p.memory_budget());
    let buffer = (limit / 8).clamp(MIB / 4, 32 * MIB);
    // Lote chico: es lo que tarda en notarse una cancelación.
    let batch = (limit / 32).clamp(MIB / 8, MIB);
    let mut index = SpillWriter::create(index_path(&req.output)?, grid, buffer, &budget)?;
    let mut keep = [req.classes.is_none(); 256];
    match &req.classes {
        Some(v) => v.iter().for_each(|c| keep[usize::from(*c)] = true),
        None => NOISE_CLASSES
            .iter()
            .for_each(|c| keep[usize::from(*c)] = false),
    }
    let mut hist = [0u64; 256];
    let (mut read, mut used, mut outside) = (0u64, 0u64, 0u64);
    let stage = "lectura de puntos";
    p.stage(stage);
    for path in &s.files {
        let _meta = reserve(p, metadata_bytes(path)?, "las cabeceras de un archivo LAS")?;
        let mut f = PointFile::open(path, batch)?;
        let _decode = reserve(
            p,
            batch + f.decoder_bytes(),
            "la descompresión de un archivo LAZ",
        )?;
        loop {
            p.cancel_token().check()?;
            let n = f.next_batch(|pt| {
                hist[usize::from(pt.class)] += 1;
                if pt.withheld || !keep[usize::from(pt.class)] || !req.returns.keeps(&pt) {
                    return Ok(());
                }
                let Some((c, r)) = cells.cell(pt.x, pt.y) else {
                    outside += 1;
                    return Ok(());
                };
                used += 1;
                let v = match req.attribute {
                    Attribute::Z => pt.z as f32,
                    Attribute::Intensity => f32::from(pt.intensity),
                };
                index.push(c, r, v)
            })?;
            if n == 0 {
                break;
            }
            read += n;
            p.progress(stage, read as usize, s.points as usize);
        }
    }
    let index = index.finish()?;
    let classes: Vec<(u8, u64)> = (0u8..=255).zip(hist).filter(|(_, n)| *n > 0).collect();
    rep(&mut |r| {
        r.points_read = read;
        r.points_used = used;
        r.classes.clone_from(&classes);
        r.temp_bytes = index.bytes();
        if outside > 0 && req.bounds.is_none() {
            r.warnings.push(format!(
                "{outside} puntos quedan fuera de la extensión que declaran las cabeceras y no \
                 se usaron (cabecera desactualizada): indique bounds para incluirlos"
            ));
        }
    });
    if used == 0 {
        let list: Vec<String> = classes.iter().map(|(c, n)| format!("{c}: {n}")).collect();
        return Err(invalid(format!(
            "ningún punto pasa los filtros (puntos por clase en los archivos: {})",
            list.join(", ")
        )));
    }

    // 3. Cálculo por bloques.
    let source = PointGrid {
        index: Arc::new(index),
        spec,
        stat: req.statistic,
        cell_area: res * res,
    };
    MapJob::copy(Arc::new(source), Box::new(sink))
}

/// El índice de puntos visto como ráster.
struct PointGrid {
    index: Arc<PointIndex>,
    spec: RasterSpec,
    stat: PointStat,
    cell_area: f64,
}

impl BlockSource for PointGrid {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }

    fn plan(&self, window: Window, _ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        Ok(Box::new(GridBlock {
            index: Arc::clone(&self.index),
            spec: self.spec.clone(),
            stat: self.stat,
            cell_area: self.cell_area,
            window,
        }))
    }
}

/// Un bloque por calcular: plan y datos a la vez, porque no hay E/S de red
/// que separar; la lectura del índice va con el cálculo, por trozos.
struct GridBlock {
    index: Arc<PointIndex>,
    spec: RasterSpec,
    stat: PointStat,
    cell_area: f64,
    window: Window,
}

impl ReadPlan for GridBlock {
    fn cost(&self) -> ReadCost {
        let per_cell = self.spec.dtype.size_bytes() + self.stat.scratch();
        ReadCost {
            load: 0,
            decoded: (self.window.pixels() * per_cell + READ_BUFFER) as u64,
        }
    }

    fn start(self: Box<Self>, _load: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        futures::future::ready(Ok(self as Box<dyn Fetched>)).boxed()
    }
}

impl GridBlock {
    /// Recorre los puntos de la ventana como (posición en el bloque, valor).
    fn points(&self, cancel: &CancelToken, mut f: impl FnMut(usize, f32)) -> Result<()> {
        let w = self.window;
        let g = self.index.grid();
        let (bw, bh) = g.block_size();
        for by in w.row / bh..=(w.row + w.height - 1) / bh {
            for bx in w.col / bw..=(w.col + w.width - 1) / bw {
                self.index.for_each(
                    by * g.blocks_x() + bx,
                    || cancel.check(),
                    |c, r, v| {
                        let (c, r) = (bx * bw + c, by * bh + r);
                        if c >= w.col && r >= w.row && c < w.col + w.width && r < w.row + w.height {
                            f((r - w.row) * w.width + (c - w.col), v);
                        }
                    },
                )?;
            }
        }
        Ok(())
    }
}

/// Celdas del bloque como un arreglo plano.
fn cells_mut<T: Element>(b: &mut BlockData, f: impl FnOnce(&mut [T]) -> Result<()>) -> Result<()> {
    let mut v = T::view_mut(b).ok_or_else(|| FloRastError::internal("tipo de bloque"))?;
    f(v.as_slice_mut()
        .ok_or_else(|| FloRastError::internal("bloque no contiguo"))?)
}

impl Fetched for GridBlock {
    fn decode(self: Box<Self>, cancel: &CancelToken) -> Result<BlockData> {
        let n = self.window.pixels();
        let fill = if self.stat == PointStat::Count {
            0.0
        } else {
            f64::NAN
        };
        let mut out = fill_block(&self.spec, self.window, fill)?;
        match self.stat {
            PointStat::Count => cells_mut::<u32>(&mut out, |o| {
                self.points(cancel, |i, _| o[i] = o[i].saturating_add(1))
            })?,
            // `f32::max`/`min` ignoran el NaN inicial de la celda vacía.
            PointStat::Max => {
                cells_mut::<f32>(&mut out, |o| self.points(cancel, |i, v| o[i] = o[i].max(v)))?
            }
            PointStat::Min => {
                cells_mut::<f32>(&mut out, |o| self.points(cancel, |i, v| o[i] = o[i].min(v)))?
            }
            PointStat::Mean => {
                let (mut sum, mut count) = (vec![0f64; n], vec![0u32; n]);
                self.points(cancel, |i, v| {
                    sum[i] += f64::from(v);
                    count[i] += 1;
                })?;
                cells_mut::<f32>(&mut out, |o| {
                    for ((o, s), c) in o.iter_mut().zip(&sum).zip(&count) {
                        if *c > 0 {
                            *o = (s / f64::from(*c)) as f32;
                        }
                    }
                    Ok(())
                })?;
            }
            PointStat::Density => {
                let mut count = vec![0u32; n];
                self.points(cancel, |i, _| count[i] += 1)?;
                cells_mut::<f32>(&mut out, |o| {
                    for (o, c) in o.iter_mut().zip(&count) {
                        *o = (f64::from(*c) / self.cell_area) as f32;
                    }
                    Ok(())
                })?;
            }
        }
        Ok(out)
    }
}
