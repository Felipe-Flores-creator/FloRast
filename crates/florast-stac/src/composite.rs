// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Composición temporal de un índice espectral a partir de un catálogo STAC:
//! el caso emblemático de FloRast como función de biblioteca.
//!
//! Flujo: búsqueda STAC → ítems agrupados por día solar → por día y banda, un
//! mosaico de las escenas reproyectadas a la grilla de salida (bandas de
//! reflectancia en bilineal, SCL en vecino más cercano; gana la escena
//! adquirida primero, como en odc-stac) → una pila por banda (los días se leen
//! uno a uno por bloque) → grafo: índice enmascarado por día y estadístico
//! temporal → COG Float32. Con un polígono (`aoi`), la grilla cubre su
//! rectángulo envolvente y todo lo que queda fuera del polígono sale sin
//! dato.
//!
//! [`prepare`] arma el trabajo dentro de [`Engine::spawn_prepared`]
//! (`florast_core::Engine::spawn_prepared`): la búsqueda y la apertura de los
//! COG corren en el hilo del trabajo, se pueden cancelar y publican su etapa
//! en el progreso. La usan el binario `emblematic`, los bindings de Python y
//! el trabajador aislado.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use florast_core::{BlockSource, DType, FloRastError, MapJob, Prepare, Raster, Result, Stack};
use florast_io::{CogOptions, CogSource, CogWriter, IoStats, StoreOptions};
use florast_ops::mask::mask_scl;
use florast_ops::reduce::{Count, Max, Mean, Median, Min, Percentile};
use florast_ops::{index, output_spec};
use florast_vector::zonal::{read_layer_within, reserve_vector};
use florast_vector::{PixelShapes, PolygonMask};
use florast_warp::{Grid, Hemisphere, LonLatBox, Mosaic, Resampling, Warp};
use futures::StreamExt;
use serde_json::{Value, json};

use crate::{Client, EARTH_SEARCH, Search, group_by_solar_day};

/// Índice espectral (claves de assets de Earth Search `sentinel-2-c1-l2a`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpectralIndex {
    /// (NIR − Rojo) / (NIR + Rojo).
    Ndvi,
    /// (Verde − NIR) / (Verde + NIR).
    Ndwi,
    /// (NIR − SWIR2) / (NIR + SWIR2).
    Nbr,
    /// 2,5 · (NIR − Rojo) / (NIR + 6 · Rojo − 7,5 · Azul + 1).
    Evi,
    /// (NIR − Verde) / (NIR + Verde).
    Gndvi,
    /// 1,5 · (NIR − Rojo) / (NIR + Rojo + 0,5).
    Savi,
    /// (NIR − Borde rojo 1) / (NIR + Borde rojo 1).
    Ndre,
    /// (NIR − SWIR1) / (NIR + SWIR1).
    Ndmi,
    /// (Verde − SWIR1) / (Verde + SWIR1).
    Mndwi,
    /// (SWIR1 − NIR) / (SWIR1 + NIR).
    Ndbi,
}

impl SpectralIndex {
    /// Todos los índices.
    pub const ALL: [Self; 10] = [
        Self::Ndvi,
        Self::Ndwi,
        Self::Nbr,
        Self::Evi,
        Self::Gndvi,
        Self::Savi,
        Self::Ndre,
        Self::Ndmi,
        Self::Mndwi,
        Self::Ndbi,
    ];

    /// Nombre en minúsculas.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ndvi => "ndvi",
            Self::Ndwi => "ndwi",
            Self::Nbr => "nbr",
            Self::Evi => "evi",
            Self::Gndvi => "gndvi",
            Self::Savi => "savi",
            Self::Ndre => "ndre",
            Self::Ndmi => "ndmi",
            Self::Mndwi => "mndwi",
            Self::Ndbi => "ndbi",
        }
    }

    /// Desde su nombre (ver [`Self::name`]; sin distinguir mayúsculas).
    pub fn parse(s: &str) -> Result<Self> {
        let k = s.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|i| i.name() == k)
            .ok_or_else(|| {
                FloRastError::InvalidInput(format!(
                    "índice '{s}' desconocido (use {})",
                    Self::ALL.map(Self::name).join(", ")
                ))
            })
    }

    /// Assets de reflectancia que usa, en el orden de la fórmula.
    pub fn assets(self) -> &'static [&'static str] {
        match self {
            Self::Ndvi => &["nir", "red"],
            Self::Ndwi => &["green", "nir"],
            Self::Nbr => &["nir", "swir22"],
            Self::Evi => &["nir", "red", "blue"],
            Self::Gndvi => &["nir", "green"],
            Self::Savi => &["nir", "red"],
            Self::Ndre => &["nir", "rededge1"],
            Self::Ndmi => &["nir", "swir16"],
            Self::Mndwi => &["green", "swir16"],
            Self::Ndbi => &["swir16", "nir"],
        }
    }

    /// Expresión del índice. `b`: reflectancias en el orden de
    /// [`Self::assets`].
    pub fn formula(self, b: &[Raster]) -> Raster {
        match self {
            Self::Ndvi => index::ndvi(&b[0], &b[1]),
            Self::Ndwi => index::ndwi(&b[0], &b[1]),
            Self::Nbr => index::nbr(&b[0], &b[1]),
            Self::Evi => index::evi(&b[0], &b[1], &b[2]),
            Self::Savi => index::savi(&b[0], &b[1]),
            Self::Gndvi | Self::Ndre | Self::Ndmi | Self::Mndwi | Self::Ndbi => {
                index::normalized_difference(&b[0], &b[1])
            }
        }
    }
}

/// Estadístico temporal por píxel (ignora los días sin dato).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Statistic {
    /// Mediana.
    Median,
    /// Media.
    Mean,
    /// Mínimo.
    Min,
    /// Máximo.
    Max,
    /// Número de días válidos.
    Count,
    /// Percentil `q ∈ [0, 100]`.
    Percentile(f64),
}

impl Statistic {
    /// Desde su nombre (`"median"`, `"mean"`, `"min"`, `"max"`, `"count"`,
    /// `"p90"`…).
    pub fn parse(s: &str) -> Result<Self> {
        let l = s.to_ascii_lowercase();
        match l.as_str() {
            "median" | "mediana" => Ok(Self::Median),
            "mean" | "media" => Ok(Self::Mean),
            "min" => Ok(Self::Min),
            "max" => Ok(Self::Max),
            "count" | "conteo" => Ok(Self::Count),
            _ => l
                .strip_prefix('p')
                .and_then(|q| q.parse::<f64>().ok())
                .map(Self::Percentile)
                .ok_or_else(|| {
                    FloRastError::InvalidInput(format!(
                        "estadístico '{s}' desconocido (use median, mean, min, max, count o pNN)"
                    ))
                }),
        }
    }

    fn reducer(self) -> Result<Arc<dyn florast_core::Reducer>> {
        Ok(match self {
            Self::Median => Arc::new(Median),
            Self::Mean => Arc::new(Mean),
            Self::Min => Arc::new(Min),
            Self::Max => Arc::new(Max),
            Self::Count => Arc::new(Count),
            Self::Percentile(q) => Arc::new(Percentile::new(q)?),
        })
    }
}

/// Clases SCL excluidas por defecto: sin dato, saturado, sombra de nube,
/// nubes de probabilidad media y alta, cirros.
pub const DEFAULT_SCL_EXCLUDE: [f64; 6] = [0.0, 1.0, 3.0, 8.0, 9.0, 10.0];

/// Pedido de composición.
#[derive(Debug, Clone)]
pub struct Composite {
    /// Raíz de la API STAC.
    pub catalog: String,
    /// Colección.
    pub collection: String,
    /// `[oeste, sur, este, norte]` en grados. Si se da `aoi`, se ignora: la
    /// región es el rectángulo envolvente del polígono.
    pub bbox: [f64; 4],
    /// Polígono de la región (GeoJSON): la salida queda sin dato fuera de él.
    pub aoi: Option<PathBuf>,
    /// Intervalo RFC 3339.
    pub datetime: String,
    /// Nubosidad máxima de la escena (`eo:cloud_cover < max`), si se da.
    pub max_cloud: Option<f64>,
    /// Índice.
    pub index: SpectralIndex,
    /// Estadístico temporal.
    pub statistic: Statistic,
    /// Clases SCL excluidas (vacío: sin máscara de SCL).
    pub scl_exclude: Vec<f64>,
    /// Zona UTM de la grilla; `None`: la del centro de `bbox`.
    pub utm_zone: Option<u8>,
    /// Resolución en metros.
    pub resolution: f64,
    /// Ruta del COG de salida.
    pub output: PathBuf,
    /// Opciones del COG.
    pub cog: CogOptions,
    /// Omitir (y registrar) las escenas que no se pueden abrir, en vez de
    /// abortar.
    pub skip_failed: bool,
}

impl Composite {
    /// Pedido con los valores del caso emblemático: Earth Search
    /// `sentinel-2-c1-l2a`, NDVI, mediana, máscara SCL por defecto, 10 m.
    pub fn new(bbox: [f64; 4], datetime: &str, output: impl Into<PathBuf>) -> Self {
        Self {
            catalog: EARTH_SEARCH.into(),
            collection: "sentinel-2-c1-l2a".into(),
            bbox,
            aoi: None,
            datetime: datetime.into(),
            max_cloud: None,
            index: SpectralIndex::Ndvi,
            statistic: Statistic::Median,
            scl_exclude: DEFAULT_SCL_EXCLUDE.to_vec(),
            utm_zone: None,
            resolution: 10.0,
            output: output.into(),
            cog: CogOptions::default(),
            skip_failed: false,
        }
    }
}

/// Lo que la preparación averiguó (para informar al usuario y para las
/// referencias de comparación).
#[derive(Debug, Default)]
pub struct CompositeReport {
    /// Ítems devueltos por la búsqueda.
    pub items: usize,
    /// Días solares con datos sobre la grilla.
    pub days: Vec<String>,
    /// EPSG de la grilla de salida.
    pub epsg: u32,
    /// Ancho y alto de la grilla.
    pub size: (usize, usize),
    /// Escenas usadas por día (JSON: día, escenas con id, fecha y URL por
    /// banda), más la grilla.
    pub manifest: Value,
    /// Contadores de E/S de cada COG abierto.
    pub io: Vec<Arc<IoStats>>,
    /// Avisos (escenas omitidas, etc.).
    pub warnings: Vec<String>,
}

impl CompositeReport {
    /// Bytes leídos y pedidos hechos hasta ahora.
    pub fn io_totals(&self) -> (u64, u64) {
        (
            self.io.iter().map(|s| s.bytes()).sum(),
            self.io.iter().map(|s| s.requests()).sum(),
        )
    }
}

/// Zona UTM (1–60) y hemisferio del centro de `bbox`.
pub fn utm_zone_of(bbox: [f64; 4]) -> (u8, Hemisphere) {
    let lon = (bbox[0] + bbox[2]) / 2.0;
    let lat = (bbox[1] + bbox[3]) / 2.0;
    let zone = (((lon + 180.0) / 6.0).floor() as i64 + 1).clamp(1, 60) as u8;
    let h = if lat < 0.0 {
        Hemisphere::South
    } else {
        Hemisphere::North
    };
    (zone, h)
}

/// Escena reproyectada: (clave de prioridad "hora id", fuente en la grilla).
type Part = (String, Arc<dyn BlockSource>);

/// Arma el trabajo de la composición. Pensada para
/// `Engine::spawn_prepared`; `report` recibe lo averiguado a medida que se
/// conoce (los contadores de E/S siguen sumando durante la ejecución).
pub fn prepare(
    req: &Composite,
    p: &mut Prepare<'_>,
    report: &Arc<Mutex<CompositeReport>>,
) -> Result<MapJob> {
    // Polígono de la región: se lee primero (su envolvente es la región).
    let budget = Arc::clone(p.memory_budget());
    let aoi = match &req.aoi {
        Some(path) => {
            p.stage("lectura del polígono");
            let layer = read_layer_within(path, budget.limit())?;
            let b = layer.lonlat_bounds()?;
            Some((layer, b))
        }
        None => None,
    };
    let bbox = aoi.as_ref().map_or(req.bbox, |a| a.1);
    let [w, s, e, n] = bbox;
    if !(w < e && s < n && (-180.0..=180.0).contains(&w) && (-90.0..=90.0).contains(&s)) {
        return Err(FloRastError::InvalidInput(format!(
            "bbox {:?} no válido: se espera [oeste, sur, este, norte] en grados, con oeste < este y sur < norte",
            bbox
        )));
    }
    if !(req.resolution.is_finite() && req.resolution > 0.0) {
        return Err(FloRastError::InvalidInput(format!(
            "resolución {} no válida",
            req.resolution
        )));
    }
    let reducer = req.statistic.reducer()?;
    let rep = |f: &mut dyn FnMut(&mut CompositeReport)| {
        if let Ok(mut r) = report.lock() {
            f(&mut r);
        }
    };

    // 1. Búsqueda.
    p.stage("búsqueda STAC");
    let mut search = Search::new(&req.collection, bbox, &req.datetime);
    if let Some(c) = req.max_cloud {
        search = search.filter("eo:cloud_cover", "lt", c.into());
    }
    let client = Client::new(&req.catalog)?;
    let items = p.block_on(async move { client.search(&search).await })?;
    let days = group_by_solar_day(&items);
    rep(&mut |r| r.items = items.len());
    if days.is_empty() {
        return Err(FloRastError::InvalidInput(format!(
            "la búsqueda en {} ({}, {}, {:?}) no devolvió escenas",
            req.catalog, req.collection, req.datetime, bbox
        )));
    }

    // 2. Grilla de salida.
    let (auto_zone, hemi) = utm_zone_of(bbox);
    let zone = req.utm_zone.unwrap_or(auto_zone);
    let region = LonLatBox {
        west: w,
        south: s,
        east: e,
        north: n,
    };
    let grid = Grid::utm(zone, hemi, req.resolution, region)?;
    let epsg = match hemi {
        Hemisphere::North => 32600,
        Hemisphere::South => 32700,
    } + u32::from(zone);
    rep(&mut |r| {
        r.epsg = epsg;
        r.size = (grid.width, grid.height);
    });

    // 3. Apertura de los COG (encabezados), en paralelo.
    p.stage("apertura de escenas");
    let mut bands: Vec<(&str, Resampling)> = req
        .index
        .assets()
        .iter()
        .map(|k| (*k, Resampling::Bilinear))
        .collect();
    let use_scl = !req.scl_exclude.is_empty();
    if use_scl {
        bands.push(("scl", Resampling::Nearest));
    }
    let mut jobs = Vec::new();
    for (d, (_, its)) in days.iter().enumerate() {
        for it in its {
            // Prioridad del mosaico del día: hora de adquisición y luego id
            // (la convención de odc-stac: gana la primera).
            let order = format!("{} {}", it.datetime().unwrap_or(""), it.id);
            for (b, (key, _)) in bands.iter().enumerate() {
                jobs.push((d, b, order.clone(), it.href(key)?.to_string()));
            }
        }
    }
    let store = StoreOptions::default();
    let opened: Vec<_> = p.block_on(async move {
        Ok(futures::stream::iter(jobs)
            .map(|(d, b, id, url)| {
                let store = store.clone();
                async move {
                    let r = CogSource::open(&url, &store).await;
                    (d, b, id, url, r)
                }
            })
            .buffer_unordered(32)
            .collect::<Vec<_>>()
            .await)
    })?;

    // 4. Mosaicos por día y banda (solo escenas que tocan la grilla).
    p.stage("planificación");
    let mut per: Vec<Vec<Vec<Part>>> = vec![vec![Vec::new(); bands.len()]; days.len()];
    let mut used: Vec<Vec<Value>> = vec![Vec::new(); days.len()];
    let mut failed: Vec<String> = Vec::new();
    let mut sorted = opened;
    sorted.sort_by(|x, y| (x.0, x.2.as_str(), x.1).cmp(&(y.0, y.2.as_str(), y.1)));
    for (d, b, id, url, r) in sorted {
        let src = match r {
            Ok(s) => s,
            Err(e) if req.skip_failed && !e.is_cancelled() => {
                failed.push(id.clone());
                rep(&mut |r| r.warnings.push(format!("escena omitida ({url}): {e}")));
                continue;
            }
            Err(e) => return Err(e),
        };
        let stats = Arc::clone(src.io_stats());
        rep(&mut |r| r.io.push(Arc::clone(&stats)));
        let warp = Warp::new(Arc::new(src), &grid, bands[b].1)?;
        if warp.footprint().is_none() {
            continue;
        }
        let (dt, item) = id.split_once(' ').unwrap_or(("", id.as_str()));
        if !used[d].iter().any(|v| v["order"] == id.as_str()) {
            used[d].push(json!({ "order": id, "id": item, "datetime": dt }));
        }
        if let Some(o) = used[d].iter_mut().find(|v| v["order"] == id.as_str()) {
            o[bands[b].0] = url.clone().into();
        }
        per[d][b].push((id, Arc::new(warp)));
    }
    // Una escena con alguna banda omitida se quita de todas las bandas, para
    // no mezclar en un día bandas de escenas distintas.
    if !failed.is_empty() {
        for bands_of_day in &mut per {
            for parts in bands_of_day.iter_mut() {
                parts.retain(|(id, _)| !failed.contains(id));
            }
        }
        for u in &mut used {
            u.retain(|v| !failed.iter().any(|f| v["order"] == f.as_str()));
        }
    }
    let mut stacks: Vec<Vec<Arc<dyn BlockSource>>> = vec![Vec::new(); bands.len()];
    let mut day_names = Vec::new();
    for (d, per_band) in per.into_iter().enumerate() {
        if per_band.iter().any(Vec::is_empty) {
            continue;
        }
        day_names.push(days[d].0.clone());
        for (b, mut parts) in per_band.into_iter().enumerate() {
            parts.sort_by(|x, y| x.0.cmp(&y.0));
            let srcs: Vec<Arc<dyn BlockSource>> = parts.into_iter().map(|p| p.1).collect();
            let m: Arc<dyn BlockSource> = if srcs.len() == 1 {
                Arc::clone(&srcs[0])
            } else {
                Arc::new(Mosaic::new(srcs)?)
            };
            stacks[b].push(m);
        }
    }
    let n_days = day_names.len();
    if n_days == 0 {
        return Err(FloRastError::InvalidInput(format!(
            "ninguna de las {} escenas encontradas cubre la región {:?}",
            items.len(),
            bbox
        )));
    }
    let manifest: Vec<Value> = days
        .iter()
        .zip(&used)
        .filter(|(_, u)| !u.is_empty())
        .map(|((day, _), u)| json!({ "day": day, "scenes": u }))
        .collect();
    let manifest = json!({
        "bbox": bbox, "epsg": epsg, "transform": grid.transform.0,
        "width": grid.width, "height": grid.height, "days": manifest
    });
    rep(&mut |r| {
        r.days = day_names.clone();
        r.manifest = manifest.clone();
    });

    // 5. Pilas por banda y grafo.
    let stacks: Vec<Arc<dyn BlockSource>> = stacks
        .into_iter()
        .map(|m| Stack::new(m).map(|s| Arc::new(s) as Arc<dyn BlockSource>))
        .collect::<Result<_>>()?;
    let n_refl = req.index.assets().len();
    let mut series = Vec::with_capacity(n_days);
    for k in 0..n_days {
        let refl = stacks[..n_refl]
            .iter()
            .map(|st| Raster::source(Arc::clone(st), k))
            .collect::<Result<Vec<_>>>()?;
        let mut v = req.index.formula(&refl);
        if use_scl {
            let scl = Raster::source(Arc::clone(&stacks[n_refl]), k)?;
            v = mask_scl(&v, &scl, &req.scl_exclude);
        }
        series.push(v);
    }
    let mut out = Raster::reduce(&series, reducer)?;
    let spec = output_spec(stacks[0].spec(), 1, DType::F32, None);
    if let Some((layer, _)) = aoi {
        let shapes = PixelShapes::new(&layer, &spec)?;
        drop(layer);
        let memory = reserve_vector(&budget, shapes.bytes(), "el polígono de la región")?;
        if shapes.union_bounds().is_none() {
            return Err(FloRastError::InvalidInput(
                "el polígono de la región no cubre el centro de ningún píxel de la grilla".into(),
            ));
        }
        let mask = PolygonMask::new(Arc::new(shapes), &spec, Some(Arc::new(memory)))?;
        out = out.mask(&Raster::source(Arc::new(mask), 0)?);
    }
    let sink = CogWriter::create(&req.output, spec, req.cog)?;
    let (job, _info) = florast_core::map_job(&[out], Box::new(sink))?;
    Ok(job)
}
