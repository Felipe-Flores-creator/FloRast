// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Estadísticas zonales por polígono, por bloques y con memoria acotada.
//!
//! Diseño (ver `docs/DESIGN.md` §10 octies): el trabajo es un `MapJob`
//! normal del motor cuya salida no es un ráster sino un [`ZonalSink`]:
//!
//! 1. la función de mapeo entrega los valores del bloque en `f64` (sin dato
//!    = NaN, con la escala y el desplazamiento de la banda ya aplicados);
//! 2. el "codificador" (corre en el pool de cómputo) rasteriza los polígonos
//!    que tocan el bloque y resume sus píxeles en acumuladores parciales
//!    (conteo, suma compensada, media y M2 de Welford, mínimo, máximo);
//! 3. el destino recibe los parciales **en orden de bloque** (el motor
//!    escribe en orden) y los combina: el resultado no depende del número de
//!    hilos ni del orden en que terminan los bloques.
//!
//! La memoria es la del motor (bloques en vuelo) más la de las geometrías y
//! un acumulador por elemento, reservadas en el presupuesto antes de empezar.
//! Solo se leen los bloques que cubren los polígonos.
//!
//! No hay mediana ni percentiles por zona: exigen guardar todos los valores
//! de cada zona, que no tiene cota de memoria.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use florast_core::{
    Block, BlockData, BlockEncoder, BlockSink, BlockSource, CancelToken, ChunkGrid, DType,
    FloRastError, MapJob, Prepare, Raster, RasterSpec, Reservation, Result, Window,
};
use florast_io::{CogSource, IoStats, StoreOptions};
use serde_json::Value;

use crate::geojson::Layer;
use crate::pixel::{PixelShapes, Scratch};

/// Estadísticas de un elemento. Sin píxeles válidos, `count` es 0 y el
/// resto NaN.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ZonalStats {
    /// Píxeles válidos (centro dentro del polígono y con dato).
    pub count: u64,
    /// Suma.
    pub sum: f64,
    /// Media.
    pub mean: f64,
    /// Mínimo.
    pub min: f64,
    /// Máximo.
    pub max: f64,
    /// Desviación estándar poblacional (divide por `count`, como QGIS).
    pub stdev: f64,
}

/// Acumulador combinable.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Acc {
    n: u64,
    /// Suma de Neumaier: `sum + comp`.
    sum: f64,
    comp: f64,
    mean: f64,
    m2: f64,
    min: f64,
    max: f64,
}

const RECORD: usize = 4 + 8 * 7;

impl Acc {
    const EMPTY: Self = Self {
        n: 0,
        sum: 0.0,
        comp: 0.0,
        mean: 0.0,
        m2: 0.0,
        min: f64::INFINITY,
        max: f64::NEG_INFINITY,
    };

    fn add_sum(&mut self, v: f64) {
        let t = self.sum + v;
        if self.sum.abs() >= v.abs() {
            self.comp += (self.sum - t) + v;
        } else {
            self.comp += (v - t) + self.sum;
        }
        self.sum = t;
    }

    fn push(&mut self, v: f64) {
        self.n += 1;
        self.add_sum(v);
        let d = v - self.mean;
        self.mean += d / self.n as f64;
        self.m2 += d * (v - self.mean);
        self.min = self.min.min(v);
        self.max = self.max.max(v);
    }

    /// Combinación de Chan et al. para media y M2.
    fn merge(&mut self, o: &Acc) {
        if o.n == 0 {
            return;
        }
        if self.n == 0 {
            *self = *o;
            return;
        }
        let (na, nb) = (self.n as f64, o.n as f64);
        let n = na + nb;
        let d = o.mean - self.mean;
        self.mean += d * nb / n;
        self.m2 += o.m2 + d * d * na * nb / n;
        self.add_sum(o.sum);
        self.comp += o.comp;
        self.min = self.min.min(o.min);
        self.max = self.max.max(o.max);
        self.n += o.n;
    }

    fn stats(&self) -> ZonalStats {
        if self.n == 0 {
            return ZonalStats {
                count: 0,
                sum: f64::NAN,
                mean: f64::NAN,
                min: f64::NAN,
                max: f64::NAN,
                stdev: f64::NAN,
            };
        }
        ZonalStats {
            count: self.n,
            sum: self.sum + self.comp,
            mean: self.mean,
            min: self.min,
            max: self.max,
            stdev: (self.m2 / self.n as f64).max(0.0).sqrt(),
        }
    }

    fn write(&self, i: u32, out: &mut Vec<u8>) {
        out.extend_from_slice(&i.to_le_bytes());
        out.extend_from_slice(&self.n.to_le_bytes());
        for v in [self.sum, self.comp, self.mean, self.m2, self.min, self.max] {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }

    fn read(rec: &[u8]) -> Option<(usize, Self)> {
        let u = |a: usize, b: usize| rec.get(a..b);
        let i = u32::from_le_bytes(u(0, 4)?.try_into().ok()?) as usize;
        let n = u64::from_le_bytes(u(4, 12)?.try_into().ok()?);
        let f = |k: usize| -> Option<f64> {
            Some(f64::from_le_bytes(
                u(12 + 8 * k, 20 + 8 * k)?.try_into().ok()?,
            ))
        };
        Some((
            i,
            Self {
                n,
                sum: f(0)?,
                comp: f(1)?,
                mean: f(2)?,
                m2: f(3)?,
                min: f(4)?,
                max: f(5)?,
            },
        ))
    }
}

/// Resume los píxeles de cada polígono en un bloque.
struct ZonalEncoder {
    shapes: Arc<PixelShapes>,
}

impl BlockEncoder for ZonalEncoder {
    fn encode(&self, block: &Block, cancel: &CancelToken) -> Result<Vec<u8>> {
        let BlockData::F64(a) = &block.data else {
            return Err(FloRastError::internal(
                "estadísticas zonales: se esperaba un bloque f64",
            ));
        };
        let w = block.window;
        let mut out = Vec::new();
        let mut sc = Scratch::default();
        for (k, i) in self.shapes.touching(w).enumerate() {
            if k % 64 == 0 {
                cancel.check()?;
            }
            let mut acc = Acc::EMPTY;
            self.shapes.spans(i, w, &mut sc, |r, c0, c1| {
                for c in c0..c1 {
                    let v = a[[0, r, c]];
                    if !v.is_nan() {
                        acc.push(v);
                    }
                }
            });
            if acc.n > 0 {
                acc.write(i as u32, &mut out);
            }
        }
        Ok(out)
    }

    fn cost(&self, window: Window) -> u64 {
        (self.shapes.touching(window).count() * RECORD) as u64
            + Scratch::cost(self.shapes.max_edges())
    }
}

/// Destino de las estadísticas zonales: combina los parciales de cada bloque
/// en orden y, al terminar, escribe un CSV (de forma atómica: archivo
/// temporal y renombrado).
///
/// Columnas: `fid` (posición del elemento en la capa, desde 0), `id` (si
/// algún elemento lo tiene), los atributos de la capa y `_count`, `_sum`,
/// `_mean`, `_min`, `_max`, `_stdev` (los nombres de QGIS con el prefijo por
/// defecto). Sin píxeles válidos, las estadísticas quedan vacías y `_count`
/// es 0.
pub struct ZonalSink {
    spec: RasterSpec,
    grid: ChunkGrid,
    encoder: Arc<ZonalEncoder>,
    layer: Layer,
    accs: Vec<Acc>,
    output: PathBuf,
    report: Option<Arc<Mutex<ZonalReport>>>,
    _memory: Option<Reservation>,
}

impl ZonalSink {
    /// Crea el destino sobre la grilla `transform`/`crs` de `width × height`
    /// (la del ráster leído), con bloques de `block × block`. `layer` aporta
    /// los atributos (sus anillos no se usan) y `shapes` los polígonos ya en
    /// esa grilla.
    pub fn new(
        like: &RasterSpec,
        block: usize,
        shapes: Arc<PixelShapes>,
        layer: Layer,
        output: impl Into<PathBuf>,
        memory: Option<Reservation>,
    ) -> Result<Self> {
        if shapes.len() != layer.features.len() {
            return Err(FloRastError::internal("polígonos y atributos no coinciden"));
        }
        let spec = RasterSpec::new(
            like.width,
            like.height,
            1,
            DType::F64,
            like.transform,
            like.crs,
        )?
        .with_nodata(Some(f64::NAN));
        let grid = ChunkGrid::new(spec.width, spec.height, block, block)?;
        let output = output.into();
        if output.file_name().is_none() {
            return Err(FloRastError::InvalidInput(format!(
                "ruta de salida sin nombre: {}",
                output.display()
            )));
        }
        Ok(Self {
            spec,
            grid,
            accs: vec![Acc::EMPTY; layer.features.len()],
            encoder: Arc::new(ZonalEncoder { shapes }),
            layer,
            output,
            report: None,
            _memory: memory,
        })
    }

    /// Al terminar, copia las estadísticas en `report`.
    pub fn with_report(mut self, report: Arc<Mutex<ZonalReport>>) -> Self {
        self.report = Some(report);
        self
    }

    /// Estadísticas acumuladas hasta ahora, una por elemento.
    pub fn stats(&self) -> Vec<ZonalStats> {
        self.accs.iter().map(Acc::stats).collect()
    }

    fn write_csv(&self, path: &Path) -> Result<()> {
        let io = |e| FloRastError::io(path, e);
        let f = File::create(path).map_err(io)?;
        let mut w = BufWriter::new(f);
        let has_id = self.layer.features.iter().any(|f| f.id.is_some());
        let mut keys: Vec<&str> = Vec::new();
        for f in &self.layer.features {
            for k in f.properties.keys() {
                if !keys.contains(&k.as_str()) {
                    keys.push(k);
                }
            }
        }
        let mut row: Vec<String> = vec!["fid".into()];
        if has_id {
            row.push("id".into());
        }
        row.extend(keys.iter().map(|k| (*k).to_string()));
        row.extend(
            ["_count", "_sum", "_mean", "_min", "_max", "_stdev"]
                .iter()
                .map(|s| (*s).to_string()),
        );
        write_row(&mut w, &row).map_err(io)?;
        for (i, (f, acc)) in self.layer.features.iter().zip(&self.accs).enumerate() {
            row.clear();
            row.push(i.to_string());
            if has_id {
                row.push(f.id.as_ref().map(value_text).unwrap_or_default());
            }
            for k in &keys {
                row.push(f.properties.get(*k).map(value_text).unwrap_or_default());
            }
            let s = acc.stats();
            row.push(s.count.to_string());
            for v in [s.sum, s.mean, s.min, s.max, s.stdev] {
                row.push(if v.is_nan() {
                    String::new()
                } else {
                    v.to_string()
                });
            }
            write_row(&mut w, &row).map_err(io)?;
        }
        w.flush().map_err(io)?;
        w.into_inner()
            .map_err(|e| io(e.into_error()))?
            .sync_all()
            .map_err(io)
    }
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        o => o.to_string(),
    }
}

fn write_row(w: &mut impl Write, fields: &[String]) -> std::io::Result<()> {
    for (k, f) in fields.iter().enumerate() {
        if k > 0 {
            w.write_all(b",")?;
        }
        if f.contains([',', '"', '\n', '\r']) {
            write!(w, "\"{}\"", f.replace('"', "\"\""))?;
        } else {
            w.write_all(f.as_bytes())?;
        }
    }
    w.write_all(b"\r\n")
}

impl BlockSink for ZonalSink {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }

    fn grid(&self) -> ChunkGrid {
        self.grid
    }

    fn encoder(&self) -> Arc<dyn BlockEncoder> {
        Arc::clone(&self.encoder) as Arc<dyn BlockEncoder>
    }

    fn write(&mut self, _index: usize, encoded: Vec<u8>) -> Result<()> {
        if !encoded.len().is_multiple_of(RECORD) {
            return Err(FloRastError::internal("parcial zonal de largo inválido"));
        }
        for rec in encoded.as_chunks::<RECORD>().0 {
            let (i, acc) =
                Acc::read(rec).ok_or_else(|| FloRastError::internal("parcial zonal ilegible"))?;
            self.accs
                .get_mut(i)
                .ok_or_else(|| FloRastError::internal("parcial zonal de un elemento inexistente"))?
                .merge(&acc);
        }
        Ok(())
    }

    fn commit(self: Box<Self>) -> Result<PathBuf> {
        let name = self
            .output
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        // Mismo patrón que `CogWriter`: el modo aislado sabe limpiarlo.
        let tmp = self.output.with_file_name(format!(
            ".{name}.florast-tmp-{}-{nanos}",
            std::process::id()
        ));
        let r = self.write_csv(&tmp).and_then(|()| {
            std::fs::rename(&tmp, &self.output).map_err(|e| FloRastError::io(&self.output, e))
        });
        if let Err(e) = r {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Some(rep) = &self.report
            && let Ok(mut r) = rep.lock()
        {
            r.stats = self.stats();
        }
        Ok(self.output.clone())
    }
}

/// Pedido de estadísticas zonales.
#[derive(Debug, Clone)]
pub struct Zonal {
    /// Ráster: COG o GeoTIFF en mosaicos, ruta local o URL `http(s)://`.
    pub raster: String,
    /// Banda (desde 1).
    pub band: usize,
    /// GeoJSON con los polígonos.
    pub zones: PathBuf,
    /// CSV de salida.
    pub output: PathBuf,
    /// Lado del bloque de trabajo, en píxeles.
    pub block_size: usize,
}

impl Zonal {
    /// Pedido con banda 1 y bloques de 512.
    pub fn new(raster: &str, zones: impl Into<PathBuf>, output: impl Into<PathBuf>) -> Self {
        Self {
            raster: raster.into(),
            band: 1,
            zones: zones.into(),
            output: output.into(),
            block_size: 512,
        }
    }
}

/// Lo que averiguó la preparación (y, al terminar, las estadísticas).
#[derive(Debug, Default)]
pub struct ZonalReport {
    /// Elementos de la capa.
    pub features: usize,
    /// Elementos que tocan el ráster.
    pub features_inside: usize,
    /// Tamaño del ráster.
    pub raster_size: (usize, usize),
    /// Ventana del ráster que se lee (la que cubre los polígonos).
    pub window: Option<Window>,
    /// Memoria reservada para geometrías y acumuladores (bytes).
    pub vector_bytes: u64,
    /// Contadores de E/S del ráster.
    pub io: Vec<Arc<IoStats>>,
    /// Avisos.
    pub warnings: Vec<String>,
    /// Estadísticas por elemento (al terminar).
    pub stats: Vec<ZonalStats>,
}

impl ZonalReport {
    /// Bytes leídos y pedidos hechos hasta ahora.
    pub fn io_totals(&self) -> (u64, u64) {
        (
            self.io.iter().map(|s| s.bytes()).sum(),
            self.io.iter().map(|s| s.requests()).sum(),
        )
    }
}

const MIB: f64 = 1024.0 * 1024.0;

/// Fracción máxima del presupuesto que pueden ocupar los datos vectoriales:
/// el resto queda para los bloques.
pub const VECTOR_BUDGET_FRACTION: u64 = 4;

/// Lee una capa de polígonos comprobando antes que el archivo no supere la
/// parte del presupuesto reservada a datos vectoriales.
pub fn read_layer_within(path: &Path, limit: u64) -> Result<Layer> {
    let size = std::fs::metadata(path)
        .map_err(|e| FloRastError::io(path, e))?
        .len();
    let max = limit / VECTOR_BUDGET_FRACTION;
    if size > max {
        return Err(FloRastError::OutOfMemory {
            needed: size,
            context: format!(
                "el GeoJSON '{}' ocupa {:.1} MiB, más de 1/{VECTOR_BUDGET_FRACTION} del límite de \
                 memoria ({:.1} MiB). Aumente el límite, simplifique la capa o divídala",
                path.display(),
                size as f64 / MIB,
                limit as f64 / MIB
            ),
        });
    }
    Layer::read(path)
}

/// Reserva `bytes` de datos vectoriales en el presupuesto, o explica por
/// qué no caben.
pub fn reserve_vector(
    budget: &Arc<florast_core::MemoryBudget>,
    bytes: u64,
    what: &str,
) -> Result<Reservation> {
    let limit = budget.limit();
    let too_big = |extra: &str| FloRastError::OutOfMemory {
        needed: bytes,
        context: format!(
            "{what} necesitan {:.1} MiB{extra} (límite de memoria {:.1} MiB). Aumente el límite, \
             simplifique la capa o divídala",
            bytes as f64 / MIB,
            limit as f64 / MIB
        ),
    };
    if bytes > limit / VECTOR_BUDGET_FRACTION {
        return Err(too_big(&format!(
            ", más de 1/{VECTOR_BUDGET_FRACTION} del límite"
        )));
    }
    budget
        .try_reserve(bytes)
        .ok_or_else(|| too_big(" y no hay tanta memoria libre en el motor"))
}

/// Memoria aproximada de los atributos de una capa (bytes).
fn properties_bytes(layer: &Layer) -> u64 {
    fn v(x: &Value) -> u64 {
        32 + match x {
            Value::String(s) => s.len() as u64,
            Value::Array(a) => a.iter().map(v).sum(),
            Value::Object(o) => o.iter().map(|(k, x)| k.len() as u64 + v(x)).sum(),
            _ => 0,
        }
    }
    layer
        .features
        .iter()
        .map(|f| {
            64 + f.id.as_ref().map_or(0, v)
                + f.properties
                    .iter()
                    .map(|(k, x)| k.len() as u64 + v(x))
                    .sum::<u64>()
        })
        .sum()
}

/// Ventana `w` ampliada a la grilla de teselas `(tw, th)` del ráster.
fn align(w: Window, tile: (usize, usize), size: (usize, usize)) -> Window {
    let (tw, th) = (tile.0.max(1), tile.1.max(1));
    let c0 = w.col / tw * tw;
    let r0 = w.row / th * th;
    let c1 = (w.col + w.width)
        .div_ceil(tw)
        .saturating_mul(tw)
        .min(size.0);
    let r1 = (w.row + w.height)
        .div_ceil(th)
        .saturating_mul(th)
        .min(size.1);
    Window::new(c0, r0, c1 - c0, r1 - r0)
}

/// Arma el trabajo de estadísticas zonales (para `Engine::spawn_prepared`).
pub fn prepare(
    req: &Zonal,
    p: &mut Prepare<'_>,
    report: &Arc<Mutex<ZonalReport>>,
) -> Result<MapJob> {
    if req.band == 0 {
        return Err(FloRastError::InvalidInput(
            "las bandas se numeran desde 1".into(),
        ));
    }
    let rep = |f: &mut dyn FnMut(&mut ZonalReport)| {
        if let Ok(mut r) = report.lock() {
            f(&mut r);
        }
    };
    let budget = Arc::clone(p.memory_budget());

    p.stage("lectura de polígonos");
    let mut layer = read_layer_within(&req.zones, budget.limit())?;
    p.cancel_token().check()?;

    p.stage("apertura del ráster");
    let src = p.block_on(CogSource::open(&req.raster, &StoreOptions::default()))?;
    let stats = Arc::clone(src.io_stats());
    rep(&mut |r| r.io.push(Arc::clone(&stats)));
    let spec = src.spec().clone();
    if req.band > spec.bands {
        return Err(FloRastError::InvalidInput(format!(
            "el ráster tiene {} banda(s); se pidió la {}",
            spec.bands, req.band
        )));
    }

    p.stage("rasterizado de polígonos");
    let shapes = PixelShapes::new(&layer, &spec)?;
    // Los anillos ya no hacen falta: quedan los lados en píxeles.
    for f in &mut layer.features {
        f.rings = Vec::new();
    }
    let window = shapes.union_bounds();
    let n = layer.features.len();
    let inside = (0..n).filter(|&i| shapes.bounds(i).is_some()).count();
    let read = match window {
        Some(w) => align(w, src.tile_size(), (spec.width, spec.height)),
        // Ningún polígono toca el ráster: un bloque mínimo, todo vacío.
        None => Window::new(0, 0, 1, 1),
    };
    let shapes = shapes.crop(read);
    let bytes = shapes.bytes() + properties_bytes(&layer) + (n * (RECORD + 8)) as u64;
    let memory = reserve_vector(&budget, bytes, "los polígonos y sus estadísticas")?;
    rep(&mut |r| {
        r.features = n;
        r.features_inside = inside;
        r.raster_size = (spec.width, spec.height);
        r.window = window.map(|_| read);
        r.vector_bytes = bytes;
        if inside < n {
            r.warnings.push(format!(
                "{} de {n} polígono(s) no cubren el centro de ningún píxel del ráster: quedan con _count = 0",
                n - inside
            ));
        }
    });

    let sub = src.with_window(read)?;
    let sub_spec = sub.spec().clone();
    let v = Raster::source(Arc::new(sub), req.band - 1)?;
    let sink = ZonalSink::new(
        &sub_spec,
        req.block_size,
        Arc::new(shapes),
        layer,
        &req.output,
        Some(memory),
    )?
    .with_report(Arc::clone(report));
    let (job, _) = florast_core::map_job(&[v], Box::new(sink))?;
    Ok(job)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn merge_equals_single_pass() {
        let vals: Vec<f64> = (0..1000)
            .map(|i| ((i * 37) % 101) as f64 * 0.25 - 7.0)
            .collect();
        let mut one = Acc::EMPTY;
        vals.iter().for_each(|&v| one.push(v));
        let mut merged = Acc::EMPTY;
        for part in vals.chunks(77) {
            let mut a = Acc::EMPTY;
            part.iter().for_each(|&v| a.push(v));
            let mut buf = Vec::new();
            a.write(3, &mut buf);
            let (i, back) = Acc::read(&buf).unwrap();
            assert_eq!((i, back), (3, a));
            merged.merge(&back);
        }
        let (s1, s2) = (one.stats(), merged.stats());
        assert_eq!(s1.count, s2.count);
        assert_eq!((s1.min, s1.max), (s2.min, s2.max));
        assert!((s1.mean - s2.mean).abs() < 1e-12);
        assert!((s1.stdev - s2.stdev).abs() < 1e-12);
        assert!((s1.sum - s2.sum).abs() < 1e-9);
        let n = vals.len() as f64;
        let mean = vals.iter().sum::<f64>() / n;
        let sd = (vals.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n).sqrt();
        assert!((s1.mean - mean).abs() < 1e-12 && (s1.stdev - sd).abs() < 1e-12);
    }

    #[test]
    fn empty_is_nan() {
        let s = Acc::EMPTY.stats();
        assert_eq!(s.count, 0);
        assert!(s.mean.is_nan() && s.stdev.is_nan());
    }

    #[test]
    fn aligns_to_tiles() {
        let w = align(Window::new(700, 10, 100, 600), (512, 512), (1000, 900));
        assert_eq!(w, Window::new(512, 0, 488, 900));
    }
}
