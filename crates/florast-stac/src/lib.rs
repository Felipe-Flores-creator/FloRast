// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! `florast-stac`: búsqueda STAC mínima.
//!
//! Solo lo que FloRast necesita: `POST /search` de la API STAC con
//! paginación (enlaces `next`), y de cada ítem su id, fecha, huella, CRS,
//! propiedades y assets. Se descartaron `stac-io` (su TLS por defecto
//! arrastra `aws-lc-sys`, C) y los modelos completos de `stac` (~158 crates
//! más para ~8 campos); ver `docs/DESIGN.md` §10 sexies.

#![warn(missing_docs)]

pub mod composite;

use std::collections::BTreeMap;
use std::time::Duration;

use florast_core::{FloRastError, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Earth Search (Element 84): Sentinel-2 L2A en COG en AWS.
pub const EARTH_SEARCH: &str = "https://earth-search.aws.element84.com/v1";

/// Parámetros de una búsqueda.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Search {
    /// Colecciones.
    pub collections: Vec<String>,
    /// Rectángulo `[oeste, sur, este, norte]` en grados.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f64; 4]>,
    /// Intervalo RFC 3339 (`"2025-12-01T00:00:00Z/2026-02-28T23:59:59Z"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub datetime: Option<String>,
    /// Filtros de la extensión `query` (p. ej. `{"eo:cloud_cover": {"lt": 60}}`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<Value>,
    /// Ítems por página.
    pub limit: usize,
    /// Máximo total de ítems (sin límite si es `None`).
    #[serde(skip)]
    pub max_items: Option<usize>,
}

impl Search {
    /// Búsqueda en `collection` dentro de `bbox` y `datetime`.
    pub fn new(collection: &str, bbox: [f64; 4], datetime: &str) -> Self {
        Self {
            collections: vec![collection.into()],
            bbox: Some(bbox),
            datetime: Some(datetime.into()),
            query: None,
            limit: 100,
            max_items: None,
        }
    }

    /// Agrega un filtro `query` (`campo` → `{"op": valor}`).
    pub fn filter(mut self, field: &str, op: &str, value: Value) -> Self {
        let q = self
            .query
            .get_or_insert_with(|| Value::Object(Default::default()));
        if let Value::Object(m) = q {
            let e = m
                .entry(field.to_string())
                .or_insert_with(|| Value::Object(Default::default()));
            if let Value::Object(f) = e {
                f.insert(op.into(), value);
            }
        }
        self
    }
}

/// Asset de un ítem.
#[derive(Debug, Clone, Deserialize)]
pub struct Asset {
    /// URL.
    pub href: String,
    /// Tipo MIME.
    #[serde(default, rename = "type")]
    pub media_type: Option<String>,
}

/// Ítem STAC (solo los campos que usa FloRast).
#[derive(Debug, Clone, Deserialize)]
pub struct Item {
    /// Identificador.
    pub id: String,
    /// Huella `[oeste, sur, este, norte]`.
    #[serde(default)]
    pub bbox: Option<Vec<f64>>,
    /// Contorno real de la imagen (GeoJSON).
    #[serde(default)]
    pub geometry: Option<Value>,
    /// Propiedades.
    pub properties: BTreeMap<String, Value>,
    /// Assets por clave (p. ej. `red`, `nir`, `scl`).
    pub assets: BTreeMap<String, Asset>,
    /// Colección.
    #[serde(default)]
    pub collection: Option<String>,
}

impl Item {
    /// Propiedad numérica.
    pub fn number(&self, key: &str) -> Option<f64> {
        self.properties.get(key).and_then(Value::as_f64)
    }

    /// Propiedad de texto.
    pub fn text(&self, key: &str) -> Option<&str> {
        self.properties.get(key).and_then(Value::as_str)
    }

    /// Fecha y hora de adquisición (texto RFC 3339).
    pub fn datetime(&self) -> Option<&str> {
        self.text("datetime")
    }

    /// `true` si el contorno de la imagen contiene el punto (grados). Sin
    /// contorno se usa la huella; sin ninguno, se supone que sí.
    pub fn covers(&self, lon: f64, lat: f64) -> bool {
        if let Some(g) = &self.geometry {
            let polygons: Vec<&Value> = match g["type"].as_str() {
                Some("Polygon") => vec![&g["coordinates"]],
                Some("MultiPolygon") => g["coordinates"].as_array().into_iter().flatten().collect(),
                _ => Vec::new(),
            };
            if !polygons.is_empty() {
                return polygons.iter().any(|p| in_ring(&p[0], lon, lat));
            }
        }
        match self.bbox.as_deref() {
            Some([w, s, e, n]) | Some([w, s, _, e, n, _]) => {
                (*w..=*e).contains(&lon) && (*s..=*n).contains(&lat)
            }
            _ => true,
        }
    }

    /// Código EPSG (`proj:code` = `"EPSG:32719"` o `proj:epsg` = 32719).
    pub fn epsg(&self) -> Option<u32> {
        if let Some(c) = self.text("proj:code") {
            return c.strip_prefix("EPSG:").and_then(|n| n.parse().ok());
        }
        self.number("proj:epsg").map(|n| n as u32)
    }

    /// URL del asset `key`.
    pub fn href(&self, key: &str) -> Result<&str> {
        self.assets
            .get(key)
            .map(|a| a.href.as_str())
            .ok_or_else(|| {
                FloRastError::InvalidInput(format!(
                    "el ítem {} no tiene el asset '{key}' (tiene: {})",
                    self.id,
                    self.assets.keys().cloned().collect::<Vec<_>>().join(", ")
                ))
            })
    }

    /// Día solar local de la adquisición (`AAAA-MM-DD`): la hora UTC
    /// desplazada `longitud / 15` horas, con la longitud del centro de la
    /// huella. Las escenas de una misma pasada del satélite comparten día
    /// solar aunque crucen la medianoche UTC.
    pub fn solar_day(&self) -> Option<String> {
        let dt = self.datetime()?;
        let lon = match self.bbox.as_deref() {
            Some([w, _, e, _]) => (w + e) / 2.0,
            Some([w, _, _, e, _, _]) => (w + e) / 2.0,
            _ => 0.0,
        };
        let secs = parse_rfc3339(dt)? + (lon / 15.0 * 3600.0).round() as i64;
        let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
        Some(format!("{y:04}-{m:02}-{d:02}"))
    }
}

/// Punto dentro de un anillo GeoJSON (regla par-impar).
fn in_ring(ring: &Value, x: f64, y: f64) -> bool {
    let pts: Vec<(f64, f64)> = ring
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| Some((p[0].as_f64()?, p[1].as_f64()?)))
        .collect();
    let mut inside = false;
    for (a, b) in pts.iter().zip(pts.iter().cycle().skip(1)) {
        if (a.1 > y) != (b.1 > y) && x < (b.0 - a.0) * (y - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
    }
    inside
}

/// Segundos desde 1970-01-01T00:00:00Z de `AAAA-MM-DDTHH:MM:SS[.f](Z|±HH:MM)`.
fn parse_rfc3339(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, se) = (n(11..13)?, n(14..16)?, n(17..19)?);
    let mut rest = &s[19..];
    if let Some(r) = rest.strip_prefix('.') {
        rest = r.trim_start_matches(|c: char| c.is_ascii_digit());
    }
    let off = match rest {
        "Z" | "z" | "" => 0,
        o if o.len() == 6 => {
            let sign = if o.starts_with('-') { -1 } else { 1 };
            sign * (o.get(1..3)?.parse::<i64>().ok()? * 3600
                + o.get(4..6)?.parse::<i64>().ok()? * 60)
        }
        _ => return None,
    };
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - off)
}

/// Días desde 1970-01-01 (algoritmo de H. Hinnant).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Agrupa ítems por día solar, en orden cronológico (dentro del día, en el
/// orden recibido). Los ítems sin fecha se omiten.
pub fn group_by_solar_day(items: &[Item]) -> Vec<(String, Vec<&Item>)> {
    let mut m: BTreeMap<String, Vec<&Item>> = BTreeMap::new();
    for it in items {
        if let Some(d) = it.solar_day() {
            m.entry(d).or_default().push(it);
        }
    }
    m.into_iter().collect()
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    features: Vec<Item>,
    #[serde(default)]
    links: Vec<Link>,
}

#[derive(Deserialize)]
struct Link {
    rel: String,
    href: String,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    body: Option<Value>,
    #[serde(default)]
    merge: bool,
}

/// Cliente de una API STAC.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    root: String,
}

/// Máximo de páginas por búsqueda (defensa ante servidores que repiten `next`).
const MAX_PAGES: usize = 1000;

impl Client {
    /// Cliente de la API en `root` (p. ej. [`EARTH_SEARCH`]).
    pub fn new(root: &str) -> Result<Self> {
        florast_io::tls::ensure_provider()?;
        let http = reqwest::Client::builder()
            .user_agent(concat!("florast/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(120))
            .build()
            .map_err(|e| net(root, "no se pudo crear el cliente HTTP", e))?;
        Ok(Self {
            http,
            root: root.trim_end_matches('/').to_string(),
        })
    }

    /// Ejecuta la búsqueda y sigue los enlaces `next` hasta agotarla (o
    /// llegar a `max_items`).
    pub async fn search(&self, s: &Search) -> Result<Vec<Item>> {
        let mut url = format!("{}/search", self.root);
        let mut body =
            serde_json::to_value(s).map_err(|e| FloRastError::internal(e.to_string()))?;
        let mut post = true;
        let mut items = Vec::new();
        for _ in 0..MAX_PAGES {
            let bytes = self.page(&url, post.then_some(&body)).await?;
            let page: Page =
                serde_json::from_slice(&bytes).map_err(|e| FloRastError::CorruptFile {
                    url: url.clone(),
                    detail: format!("respuesta STAC no válida: {e}"),
                })?;
            let got = page.features.len();
            items.extend(page.features);
            if let Some(max) = s.max_items
                && items.len() >= max
            {
                items.truncate(max);
                return Ok(items);
            }
            let Some(next) = page.links.into_iter().find(|l| l.rel == "next") else {
                return Ok(items);
            };
            if got == 0 {
                return Ok(items);
            }
            url = next.href;
            post = next
                .method
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case("POST"));
            if let Some(b) = next.body {
                body = match (next.merge, body, b) {
                    (true, Value::Object(mut a), Value::Object(b)) => {
                        a.extend(b);
                        Value::Object(a)
                    }
                    (_, _, b) => b,
                };
            }
        }
        Err(FloRastError::Network {
            url,
            message: format!("la búsqueda STAC superó {MAX_PAGES} páginas"),
            source: None,
        })
    }
}

/// Intentos por página ante fallos transitorios (red, 429, 5xx).
const ATTEMPTS: u32 = 4;
/// Espera antes del primer reintento; se duplica en cada uno.
const BACKOFF: Duration = Duration::from_millis(500);

impl Client {
    /// Pide una página (POST con `body`, o GET) con reintentos y espera
    /// exponencial ante fallos transitorios: errores de conexión o de tiempo,
    /// respuestas 429 y 5xx. Los demás errores HTTP no se reintentan.
    async fn page(&self, url: &str, body: Option<&Value>) -> Result<bytes::Bytes> {
        let mut wait = BACKOFF;
        let mut attempt = 1;
        loop {
            let req = match body {
                Some(b) => self
                    .http
                    .post(url)
                    .header("Content-Type", "application/json")
                    .body(b.to_string()),
                None => self.http.get(url),
            };
            let err = match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    match resp.bytes().await {
                        Ok(bytes) if status.is_success() => return Ok(bytes),
                        Ok(bytes) => {
                            let e = FloRastError::Network {
                                url: url.to_string(),
                                message: format!(
                                    "el servidor STAC respondió {status}: {}",
                                    String::from_utf8_lossy(&bytes)
                                        .chars()
                                        .take(300)
                                        .collect::<String>()
                                ),
                                source: None,
                            };
                            let transient = status.as_u16() == 429 || status.is_server_error();
                            if !transient {
                                return Err(e);
                            }
                            e
                        }
                        Err(e) => net(url, "la respuesta STAC se cortó", e),
                    }
                }
                Err(e) => net(url, "la búsqueda STAC falló", e),
            };
            if attempt >= ATTEMPTS {
                return Err(match err {
                    FloRastError::Network {
                        url,
                        message,
                        source,
                    } => FloRastError::Network {
                        url,
                        message: format!("{message} (tras {ATTEMPTS} intentos)"),
                        source,
                    },
                    e => e,
                });
            }
            tokio::time::sleep(wait).await;
            wait *= 2;
            attempt += 1;
        }
    }
}

fn net(url: &str, what: &str, e: reqwest::Error) -> FloRastError {
    FloRastError::Network {
        url: url.to_string(),
        message: format!("{what}; compruebe la conexión"),
        source: Some(Box::new(e)),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn rfc3339_and_solar_day() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(
            parse_rfc3339("2026-02-26T14:52:24.024000Z"),
            Some(1_772_117_544)
        );
        assert_eq!(
            parse_rfc3339("2026-02-26T11:52:24-03:00"),
            Some(1_772_117_544)
        );
        for z in [-800_000, -1, 0, 1, 59, 20_000, 2_932_896] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        let item: Item = serde_json::from_value(serde_json::json!({
            "id": "x", "bbox": [-72.3, -35.3, -71.1, -34.3],
            "properties": {"datetime": "2026-02-27T02:30:00Z", "proj:code": "EPSG:32719"},
            "assets": {"red": {"href": "https://h/B04.tif", "type": "image/tiff"}}
        }))
        .unwrap();
        // 02:30 UTC a −71,7° (−4,8 h) es el día anterior en hora solar.
        assert_eq!(item.solar_day().as_deref(), Some("2026-02-26"));
        assert_eq!(item.epsg(), Some(32719));
        assert_eq!(item.href("red").unwrap(), "https://h/B04.tif");
        assert!(item.href("nir").unwrap_err().to_string().contains("red"));
    }

    #[test]
    fn search_body_has_only_set_fields() {
        let s = Search::new(
            "sentinel-2-c1-l2a",
            [-72.1, -35.0, -70.0, -33.8],
            "2025-12-01/2026-02-28",
        )
        .filter("eo:cloud_cover", "lt", 60.into());
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["query"]["eo:cloud_cover"]["lt"], 60);
        assert!(v.get("max_items").is_none());
        assert_eq!(v["limit"], 100);
    }
}
