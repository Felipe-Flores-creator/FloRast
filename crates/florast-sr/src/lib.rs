// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! `florast-sr`: superresolución de Sentinel-2 con aprendizaje automático.
//!
//! Tres productos:
//!
//! - **2,5 m** (B04, B03, B02, B08), desde las bandas de 10 m;
//! - **5 m** con las diez bandas, o solo con las cuatro de 10 m;
//! - **10 m** con las diez bandas: las de 20 m (B05, B06, B07, B8A, B11,
//!   B12) se afinan guiadas por las de 10 m.
//!
//! De las bandas afinadas se obtienen también índices espectrales (NDVI,
//! NBR…): ver [`Request::indices`].
//!
//! La red de 2,5 m es SEN2SRLite, de ESA OpenSR (CC0-1.0). Las de 5 y 10 m
//! parten de ella y se reentrenaron para FloRast con escenas reales
//! (`tools/sr-weights/train.py`). Van incluidas en el binario: ~0,7 MB. La inferencia es Rust puro, por bloques y dentro del
//! presupuesto de memoria del motor. Ver [`SuperResolved`].
//!
//! El detalle añadido es una **estimación** aprendida, no una medición.

#![warn(missing_docs)]

pub mod net;
pub mod source;
pub mod weights;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use florast_core::{
    BlockSource, Crs, DType, FloRastError, MapJob, Prepare, Raster, RasterSpec, Reservation,
    Result, ScaleOffset, Stack, Window, map_job,
};
use florast_io::{CogOptions, CogSource, CogWriter, IoStats, StoreOptions};
pub use florast_stac::composite::SpectralIndex;
use florast_stac::{Client, EARTH_SEARCH, Item, Search};
use florast_warp::LonLatBox;
use florast_warp::merge::is_same_file;
use futures::StreamExt;
pub use source::{AllBands5m, Input, SuperResolved};

/// Bandas de 10 y 20 m: nombre oficial y nombre en Earth Search.
const BANDS: [(&str, &str); 10] = [
    ("B02", "blue"),
    ("B03", "green"),
    ("B04", "red"),
    ("B05", "rededge1"),
    ("B06", "rededge2"),
    ("B07", "rededge3"),
    ("B08", "nir"),
    ("B8A", "nir08"),
    ("B11", "swir16"),
    ("B12", "swir22"),
];

/// Nombre oficial de una banda (`"b4"`, `"B04"` y `"red"` son `"B04"`).
pub fn band_name(s: &str) -> Result<&'static str> {
    let k = s.trim().to_ascii_lowercase();
    BANDS
        .iter()
        .find(|(code, name)| {
            let code = code.to_ascii_lowercase();
            k == code || k == *name || k == code.replacen("b0", "b", 1)
        })
        .map(|b| b.0)
        .ok_or_else(|| {
            invalid(format!(
                "banda '{s}' desconocida: use B02, B03, B04, B05, B06, B07, B08, B8A, B11 o B12"
            ))
        })
}

/// Producto que se calcula.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// 2,5 m: B04, B03, B02 y B08.
    M2_5,
    /// 5 m: las diez bandas.
    M5,
    /// 10 m: las diez bandas.
    M10,
}

impl Target {
    /// Desde la resolución en metros.
    pub fn parse(resolution: f64) -> Result<Self> {
        if resolution == 2.5 {
            Ok(Self::M2_5)
        } else if resolution == 5.0 {
            Ok(Self::M5)
        } else if resolution == 10.0 {
            Ok(Self::M10)
        } else {
            Err(invalid(format!(
                "resolución {resolution} no disponible: use 10 o 5 (las diez bandas), o 2.5 \
                 (B04, B03, B02 y B08)"
            )))
        }
    }

    /// Bandas del producto, en orden.
    pub fn bands(self) -> Vec<&'static str> {
        match self {
            Self::M2_5 => vec!["B04", "B03", "B02", "B08"],
            Self::M5 | Self::M10 => BANDS.iter().map(|b| b.0).collect(),
        }
    }
}

/// Bandas que usa un índice, en el orden de su fórmula.
fn index_bands(i: SpectralIndex) -> Result<Vec<&'static str>> {
    i.assets().iter().map(|a| band_name(a)).collect()
}

/// Banda oficial → (archivo o URL, banda dentro del archivo, desde 1).
pub type Files = BTreeMap<&'static str, (String, usize)>;

/// De dónde salen las bandas.
#[derive(Debug, Clone)]
pub enum Origin {
    /// Archivos o URL dados.
    Files(Files),
    /// La escena menos nubosa de un catálogo STAC que cubre la región.
    Catalog {
        /// Raíz de la API.
        url: String,
        /// Colección.
        collection: String,
        /// Intervalo RFC 3339.
        datetime: String,
        /// Nubosidad máxima de la escena (%).
        max_cloud: Option<f64>,
    },
}

impl Origin {
    /// Sentinel-2 L2A en Earth Search.
    pub fn earth_search(datetime: &str) -> Self {
        Self::Catalog {
            url: EARTH_SEARCH.into(),
            collection: "sentinel-2-c1-l2a".into(),
            datetime: datetime.into(),
            max_cloud: None,
        }
    }
}

/// Pedido de superresolución.
#[derive(Debug, Clone)]
pub struct Request {
    /// Bandas de entrada.
    pub origin: Origin,
    /// COG de salida.
    pub output: PathBuf,
    /// Producto.
    pub target: Target,
    /// Índices que se escriben en vez de las bandas (f32, uno por banda de
    /// la salida). Vacío: se escriben las bandas.
    pub indices: Vec<SpectralIndex>,
    /// Recorte en longitud/latitud.
    pub bbox: Option<[f64; 4]>,
    /// Escala de los números digitales, si el archivo no la declara bien.
    pub scale: Option<f64>,
    /// Desplazamiento, ídem.
    pub offset: Option<f64>,
    /// Escritura.
    pub cog: CogOptions,
}

impl Request {
    /// Pedido con los valores por defecto.
    pub fn new(origin: Origin, output: impl Into<PathBuf>, target: Target) -> Self {
        Self {
            origin,
            output: output.into(),
            target,
            indices: Vec::new(),
            bbox: None,
            scale: None,
            offset: None,
            cog: CogOptions::default(),
        }
    }
}

impl Request {
    /// Bandas que se calculan, en orden. A 5 m, si ningún índice usa bandas
    /// de 20 m bastan las cuatro de 10 m.
    pub fn bands(&self) -> Result<Vec<&'static str>> {
        let fine = Target::M2_5.bands();
        if self.target == Target::M5 && !self.indices.is_empty() {
            let mut used = Vec::new();
            for i in &self.indices {
                used.extend(index_bands(*i)?);
            }
            if used.iter().all(|b| fine.contains(b)) {
                return Ok(fine);
            }
        }
        Ok(self.target.bands())
    }
}

/// Lo que averiguó la preparación.
#[derive(Debug, Default)]
pub struct Report {
    /// Escena usada (si vino de un catálogo).
    pub scene: Option<String>,
    /// Fecha de la escena.
    pub datetime: Option<String>,
    /// Nubosidad de la escena completa (%).
    pub cloud_cover: Option<f64>,
    /// Bandas o índices de la salida, en orden.
    pub bands: Vec<&'static str>,
    /// CRS.
    pub epsg: Option<u32>,
    /// Columnas y filas de la salida.
    pub size: (usize, usize),
    /// Lado del píxel de salida.
    pub pixel: f64,
    /// Contadores de E/S, uno por archivo.
    pub io: Vec<Arc<IoStats>>,
    /// Avisos.
    pub warnings: Vec<String>,
}

impl Report {
    /// Bytes leídos y pedidos hechos hasta ahora.
    pub fn io_totals(&self) -> (u64, u64) {
        (
            self.io.iter().map(|s| s.bytes()).sum(),
            self.io.iter().map(|s| s.requests()).sum(),
        )
    }
}

fn invalid(m: impl Into<String>) -> FloRastError {
    FloRastError::InvalidInput(m.into())
}

/// Elige la escena que cubre `bbox` con menos nubes (a igualdad, la última).
fn pick(items: &[Item], bbox: [f64; 4]) -> Option<&Item> {
    let [w, s, e, n] = bbox;
    let center = ((w + e) / 2.0, (s + n) / 2.0);
    let spots = [(w, s), (w, n), (e, s), (e, n), center];
    items
        .iter()
        .filter(|i| spots.iter().all(|&(x, y)| i.covers(x, y)))
        .min_by(|a, b| {
            let k = |i: &Item| i.number("eo:cloud_cover").unwrap_or(100.0);
            k(a).total_cmp(&k(b))
                .then_with(|| b.datetime().cmp(&a.datetime()))
        })
}

/// Busca la escena en el catálogo y devuelve sus bandas.
fn find_scene(req: &Request, p: &mut Prepare<'_>, report: &Mutex<Report>) -> Result<Files> {
    let Origin::Catalog {
        url,
        collection,
        datetime,
        max_cloud,
    } = &req.origin
    else {
        return Err(FloRastError::internal("búsqueda sin catálogo"));
    };
    let bbox = req
        .bbox
        .ok_or_else(|| invalid("para buscar una escena falta bbox"))?;
    let [w, s, e, n] = bbox;
    if !(w < e && s < n && (-180.0..=180.0).contains(&w) && (-90.0..=90.0).contains(&s)) {
        return Err(invalid(format!(
            "bbox {bbox:?} no válido: se espera [oeste, sur, este, norte] en grados, con oeste < \
             este y sur < norte"
        )));
    }
    p.stage("búsqueda STAC");
    let mut q = Search::new(collection, bbox, datetime);
    if let Some(c) = max_cloud {
        q = q.filter("eo:cloud_cover", "lt", (*c).into());
    }
    let client = Client::new(url)?;
    let items = p.block_on(async move { client.search(&q).await })?;
    let item = pick(&items, bbox).ok_or_else(|| {
        invalid(format!(
            "ninguna de las {} escenas encontradas cubre la región completa: amplíe las fechas o \
             reduzca la región",
            items.len()
        ))
    })?;
    if let Ok(mut r) = report.lock() {
        r.scene = Some(item.id.clone());
        r.datetime = item.datetime().map(str::to_string);
        r.cloud_cover = item.number("eo:cloud_cover");
    }
    let names = req.bands()?;
    BANDS
        .iter()
        .filter(|b| names.contains(&b.0))
        .map(|(code, key)| Ok((*code, (item.href(key)?.to_string(), 1))))
        .collect()
}

/// Bandas abiertas de una misma grilla.
fn input(
    names: &[&'static str],
    files: &Files,
    opened: &BTreeMap<String, Arc<CogSource>>,
    req: &Request,
    warnings: &mut Vec<String>,
) -> Result<Input> {
    let mut members: Vec<Arc<dyn BlockSource>> = Vec::new();
    let mut starts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut next = 0;
    let mut bands = Vec::new();
    for n in names {
        let (url, band) = files
            .get(n)
            .ok_or_else(|| invalid(format!("falta la banda {n}")))?;
        let src = opened
            .get(url)
            .ok_or_else(|| FloRastError::internal("archivo sin abrir"))?;
        let count = src.spec().bands;
        if *band == 0 || *band > count {
            return Err(invalid(format!(
                "'{url}' tiene {count} bandas: no existe la {band}"
            )));
        }
        let at = *starts.entry(url).or_insert_with(|| {
            members.push(Arc::clone(src) as Arc<dyn BlockSource>);
            let at = next;
            next += count;
            at
        });
        bands.push(at + band - 1);
    }
    let stack = Stack::new(members)?;
    let s = stack.spec();
    let declared: Vec<ScaleOffset> = bands.iter().map(|&b| s.scale_offset[b]).collect();
    let undeclared = !s.dtype.is_float() && declared.iter().all(|d| *d == ScaleOffset::default());
    if undeclared && req.scale.is_none() {
        if s.dtype.size_bytes() < 2 {
            return Err(invalid(
                "las bandas son de 8 bits (una imagen para ver, no reflectancia): use las bandas \
                 originales de Sentinel-2 o indique scale y offset",
            ));
        }
        warnings.push(format!(
            "{}: los archivos no declaran escala; se usó reflectancia = valor × 0,0001 + {}. Las \
             imágenes con procesamiento 04.00 o posterior (desde enero de 2022) suelen necesitar \
             offset=-0.1",
            names.join(", "),
            req.offset.unwrap_or(0.0)
        ));
    }
    let scale = declared
        .iter()
        .map(|d| ScaleOffset {
            scale: req.scale.unwrap_or(if undeclared { 1e-4 } else { d.scale }),
            offset: req.offset.unwrap_or(d.offset),
        })
        .collect();
    Ok(Input {
        src: Arc::new(stack),
        bands,
        scale,
    })
}

/// Comprueba el tamaño de píxel con que se entrenó la red.
fn check_pixel(s: &RasterSpec, meters: f64) -> Result<()> {
    let t = s.transform;
    let ok = |v: f64| (v - meters).abs() < 0.01 * meters;
    if t.is_north_up() && ok(t.0[1]) && ok(-t.0[5]) {
        return Ok(());
    }
    Err(invalid(format!(
        "se esperaban píxeles de {meters} m orientados al norte y hay de {} × {}: la red solo \
         vale para las bandas originales de Sentinel-2, en su proyección UTM",
        t.0[1].abs(),
        t.0[5].abs()
    )))
}

/// Píxeles de `s` que toca `bbox` (todos si no hay).
fn area(s: &RasterSpec, bbox: Option<[f64; 4]>) -> Result<Window> {
    let Some([west, south, east, north]) = bbox else {
        return Ok(Window::new(0, 0, s.width, s.height));
    };
    if s.crs == Crs::Unknown {
        return Err(invalid(
            "los archivos no declaran CRS: no se puede recortar con bbox",
        ));
    }
    let b = LonLatBox {
        west,
        south,
        east,
        north,
    }
    .bounds_in(s.crs)?;
    let t = s.transform.0;
    let span = |a: f64, b: f64, n: usize| {
        let lo = a.floor().clamp(0.0, n as f64) as usize;
        let hi = b.ceil().clamp(0.0, n as f64) as usize;
        (lo, hi.saturating_sub(lo))
    };
    let (col, width) = span((b[0] - t[0]) / t[1], (b[2] - t[0]) / t[1], s.width);
    let (row, height) = span((b[3] - t[3]) / t[5], (b[1] - t[3]) / t[5], s.height);
    if width == 0 || height == 0 {
        return Err(invalid("la región pedida queda fuera de la imagen"));
    }
    Ok(Window::new(col, row, width, height))
}

/// Expresiones de los índices sobre las bandas afinadas.
///
/// Las reflectancias negativas (ruido en agua y sombra) valen 0, como en las
/// bandas que entrega la red: así una diferencia normalizada queda siempre
/// entre −1 y 1.
fn index_exprs(req: &Request, source: Arc<dyn BlockSource>) -> Result<Vec<Raster>> {
    let names = req.bands()?;
    req.indices
        .iter()
        .map(|i| {
            let refl = index_bands(*i)?
                .into_iter()
                .map(|b| {
                    let k = names
                        .iter()
                        .position(|n| *n == b)
                        .ok_or_else(|| FloRastError::internal("índice sin su banda"))?;
                    Ok(Raster::source(Arc::clone(&source), k)?.maximum(0.0))
                })
                .collect::<Result<Vec<_>>>()?;
            Ok(i.formula(&refl))
        })
        .collect()
}

/// Comprueba que los índices se puedan calcular en el producto pedido y
/// devuelve un aviso si alguno no gana nada.
fn check_indices(req: &Request) -> Result<Option<String>> {
    let names = req.bands()?;
    let fine = Target::M2_5.bands();
    let mut same = Vec::new();
    for i in &req.indices {
        let bands = index_bands(*i)?;
        if let Some(b) = bands.iter().find(|b| !names.contains(b)) {
            return Err(invalid(format!(
                "{} usa la banda {b}, que no llega a 2,5 m: pida resolución 5 o 10",
                i.name()
            )));
        }
        if req.target == Target::M10 && bands.iter().all(|b| fine.contains(b)) {
            same.push(i.name());
        }
    }
    Ok((!same.is_empty()).then(|| {
        format!(
            "{}: a 10 m usa solo bandas que ya son de 10 m, así que sale en su resolución \
             original; para afinarlo pida resolución 5",
            same.join(", ")
        )
    }))
}

/// Arma el trabajo. Pensada para `Engine::spawn_prepared`.
pub fn prepare(req: &Request, p: &mut Prepare<'_>, report: &Arc<Mutex<Report>>) -> Result<MapJob> {
    let rep = |f: &mut dyn FnMut(&mut Report)| {
        if let Ok(mut r) = report.lock() {
            f(&mut r);
        }
    };
    let names = req.bands()?;
    let mut warnings: Vec<String> = check_indices(req)?.into_iter().collect();

    // 1. Archivos de cada banda.
    let files = match &req.origin {
        Origin::Files(f) => f.clone(),
        Origin::Catalog { .. } => find_scene(req, p, report)?,
    };
    let mut urls = Vec::new();
    for n in &names {
        let (url, _) = files.get(n).ok_or_else(|| {
            invalid(format!(
                "falta la banda {n}: este producto necesita {}",
                names.join(", ")
            ))
        })?;
        if is_same_file(&req.output, Path::new(url)) {
            return Err(invalid(format!(
                "la salida es también un archivo de entrada ('{url}'): elija otro nombre"
            )));
        }
        urls.push(url.clone());
    }
    urls.sort();
    urls.dedup();

    // 2. Cabeceras, en paralelo.
    p.stage("apertura de archivos");
    let store = StoreOptions::default();
    let opened: Vec<(String, CogSource)> = p.block_on(async move {
        let mut st = futures::stream::iter(urls)
            .map(|u| {
                let store = store.clone();
                async move { CogSource::open(&u, &store).await.map(|s| (u, s)) }
            })
            .buffered(10);
        let mut out = Vec::new();
        while let Some(r) = st.next().await {
            out.push(r?);
        }
        Ok(out)
    })?;
    let meta: u64 = opened.iter().map(|s| s.1.metadata_bytes()).sum();
    let memory: Reservation =
        p.memory_budget()
            .try_reserve(meta)
            .ok_or_else(|| FloRastError::OutOfMemory {
                needed: meta,
                context: "las cabeceras de las bandas: aumente el límite de memoria".into(),
            })?;
    rep(&mut |r| r.io = opened.iter().map(|s| Arc::clone(s.1.io_stats())).collect());
    let opened: BTreeMap<String, Arc<CogSource>> =
        opened.into_iter().map(|(u, s)| (u, Arc::new(s))).collect();

    // 3. Red y fuente.
    p.stage("planificación");
    let mut get = |n: &[&'static str]| input(n, &files, &opened, req, &mut warnings);
    let source: Arc<dyn BlockSource> = match req.target {
        Target::M2_5 => {
            let ten = get(&["B04", "B03", "B02", "B08"])?;
            check_pixel(ten.src.spec(), 10.0)?;
            let w = area(ten.src.spec(), req.bbox)?;
            Arc::new(SuperResolved::to_2m5(ten, w, Some(memory))?)
        }
        Target::M5 if names.len() == 4 => {
            let ten = get(&["B04", "B03", "B02", "B08"])?;
            check_pixel(ten.src.spec(), 10.0)?;
            let w = area(ten.src.spec(), req.bbox)?;
            Arc::new(SuperResolved::to_5m(ten, w, Some(memory))?)
        }
        Target::M5 => {
            let guide = get(&["B02", "B03", "B04", "B08"])?;
            let twenty = get(&["B05", "B06", "B07", "B8A", "B11", "B12"])?;
            check_pixel(guide.src.spec(), 10.0)?;
            check_pixel(twenty.src.spec(), 20.0)?;
            let w = area(twenty.src.spec(), req.bbox)?;
            let pick = |i: usize| (guide.bands[i], guide.scale[i]);
            let (bands, scale) = [2, 1, 0, 3].map(pick).into_iter().unzip();
            let ten = Input {
                src: Arc::clone(&guide.src),
                bands,
                scale,
            };
            // Primero la de 20 m, que comprueba que las dos grillas calcen.
            let rswir = SuperResolved::rswir_to_5m(guide, twenty, w, Some(memory))?;
            let w10 = Window::new(2 * w.col, 2 * w.row, 2 * w.width, 2 * w.height);
            let rgbn = SuperResolved::to_5m(ten, w10, None)?;
            Arc::new(AllBands5m::new(rgbn, rswir)?)
        }
        Target::M10 => {
            let ten = get(&["B02", "B03", "B04", "B08"])?;
            let twenty = get(&["B05", "B06", "B07", "B8A", "B11", "B12"])?;
            check_pixel(ten.src.spec(), 10.0)?;
            check_pixel(twenty.src.spec(), 20.0)?;
            let w = area(twenty.src.spec(), req.bbox)?;
            Arc::new(SuperResolved::to_10m(ten, twenty, w, Some(memory))?)
        }
    };
    let mut spec = source.spec().clone();
    if !req.indices.is_empty() {
        spec.dtype = DType::F32;
        spec.bands = req.indices.len();
        spec.nodata = Some(f64::NAN);
        spec.scale_offset = vec![ScaleOffset::default(); spec.bands];
    }
    rep(&mut |r| {
        r.bands = if req.indices.is_empty() {
            names.clone()
        } else {
            req.indices.iter().map(|i| i.name()).collect()
        };
        r.epsg = match spec.crs {
            Crs::Epsg(c) => Some(c),
            Crs::Unknown => None,
        };
        r.size = (spec.width, spec.height);
        r.pixel = spec.transform.0[1];
        r.warnings.append(&mut warnings);
    });
    let sink = CogWriter::create(&req.output, spec, req.cog)?;
    if req.indices.is_empty() {
        return MapJob::copy(source, Box::new(sink));
    }
    let (job, _) = map_job(&index_exprs(req, source)?, Box::new(sink))?;
    Ok(job)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn band_names() {
        for (s, e) in [
            ("red", "B04"),
            ("b4", "B04"),
            ("B8A", "B8A"),
            ("b8", "B08"),
            ("B11", "B11"),
        ] {
            assert_eq!(band_name(s).unwrap(), e);
        }
        assert!(band_name("B01").is_err());
        assert!(band_name("").is_err());
    }
}
