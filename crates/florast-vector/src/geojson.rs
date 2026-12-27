// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Lectura de polígonos desde GeoJSON (RFC 7946), sin GDAL.
//!
//! Se aceptan un `FeatureCollection` o un `Feature` con geometrías `Polygon`,
//! `MultiPolygon` o `GeometryCollection` de ellas; una geometría `null` da
//! un elemento sin área (sus estadísticas quedan vacías). Otros tipos de
//! geometría (puntos, líneas) son un error claro: no delimitan zonas.
//!
//! Coordenadas: longitud/latitud WGS 84 según RFC 7946. También se acepta el
//! miembro `crs` de la especificación de 2008 (el que escribe QGIS al exportar
//! en otro CRS), con un código EPSG (`"EPSG:32719"`,
//! `"urn:ogc:def:crs:EPSG::32719"`) o `CRS84`.
//!
//! El archivo se lee en streaming: cada posición se convierte a `(f64, f64)`
//! al vuelo, sin guardar el texto ni un árbol JSON genérico de las
//! geometrías.

use std::fmt;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use florast_core::{Crs, FloRastError, Result};
use serde::Deserialize;
use serde::de::{self, Deserializer, IgnoredAny, SeqAccess, Visitor};
use serde_json::{Map, Value};

/// Una posición `[x, y]` (se ignoran `z` y demás).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Pos(f64, f64);

impl<'de> Deserialize<'de> for Pos {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Pos;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("una posición [x, y]")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> std::result::Result<Pos, A::Error> {
                let x: f64 = s
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(0, &self))?;
                let y: f64 = s
                    .next_element()?
                    .ok_or_else(|| de::Error::invalid_length(1, &self))?;
                while s.next_element::<IgnoredAny>()?.is_some() {}
                Ok(Pos(x, y))
            }
        }
        d.deserialize_seq(V)
    }
}

// Los nombres son los tipos de GeoJSON.
#[allow(clippy::enum_variant_names)]
#[derive(Deserialize)]
#[serde(tag = "type")]
enum Geometry {
    Polygon {
        coordinates: Vec<Vec<Pos>>,
    },
    MultiPolygon {
        coordinates: Vec<Vec<Vec<Pos>>>,
    },
    GeometryCollection {
        geometries: Vec<Geometry>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct RawFeature {
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    geometry: Option<Geometry>,
    #[serde(default)]
    properties: Option<Map<String, Value>>,
}

#[derive(Deserialize)]
struct Doc {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    features: Option<Vec<RawFeature>>,
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    geometry: Option<Geometry>,
    #[serde(default)]
    properties: Option<Map<String, Value>>,
    #[serde(default)]
    crs: Option<Value>,
}

/// Un elemento: atributos y anillos de sus polígonos.
#[derive(Debug, Clone, PartialEq)]
pub struct Feature {
    /// Miembro `id` del GeoJSON, si lo tiene.
    pub id: Option<Value>,
    /// Atributos (`properties`).
    pub properties: Map<String, Value>,
    /// Anillos de todos sus polígonos (exteriores y agujeros), en las
    /// coordenadas de la capa. El interior se decide con la regla par-impar,
    /// que para polígonos válidos coincide con "exterior menos agujeros".
    pub rings: Vec<Vec<(f64, f64)>>,
}

/// Capa de polígonos.
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    /// CRS de las coordenadas.
    pub crs: Crs,
    /// Elementos, en el orden del archivo.
    pub features: Vec<Feature>,
}

fn invalid(what: &str, msg: impl fmt::Display) -> FloRastError {
    FloRastError::InvalidInput(format!("{what}: {msg}"))
}

/// Código EPSG del miembro `crs` (GeoJSON 2008).
fn parse_crs(v: &Value, what: &str) -> Result<Crs> {
    let name = v
        .get("properties")
        .and_then(|p| p.get("name"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            invalid(
                what,
                "miembro 'crs' sin 'properties.name' (use un CRS con código EPSG)",
            )
        })?;
    let upper = name.to_ascii_uppercase();
    if upper.ends_with("CRS84") {
        return Ok(Crs::Epsg(4326));
    }
    if upper.contains("EPSG") {
        let digits: String = upper
            .rsplit(|c: char| !c.is_ascii_digit())
            .next()
            .unwrap_or("")
            .to_string();
        if let Ok(code) = digits.parse::<u32>() {
            return Ok(Crs::Epsg(code));
        }
    }
    Err(FloRastError::Unsupported {
        what: format!("el CRS '{name}' del GeoJSON {what}"),
        suggestion: "exporte la capa en un CRS con código EPSG o en EPSG:4326".into(),
    })
}

fn push_rings(g: Geometry, rings: &mut Vec<Vec<(f64, f64)>>) -> std::result::Result<(), String> {
    let mut add = |ring: Vec<Pos>| {
        let mut r: Vec<(f64, f64)> = ring.into_iter().map(|p| (p.0, p.1)).collect();
        // Cerrado o no, el anillo se guarda sin repetir el primer punto.
        if r.len() > 1 && r.first() == r.last() {
            r.pop();
        }
        if r.len() >= 3 {
            rings.push(r);
        }
    };
    match g {
        Geometry::Polygon { coordinates } => coordinates.into_iter().for_each(&mut add),
        Geometry::MultiPolygon { coordinates } => {
            coordinates.into_iter().flatten().for_each(&mut add);
        }
        Geometry::GeometryCollection { geometries } => {
            for g in geometries {
                push_rings(g, rings)?;
            }
        }
        Geometry::Other => {
            return Err("solo se aceptan polígonos (Polygon, MultiPolygon)".into());
        }
    }
    Ok(())
}

fn feature(
    id: Option<Value>,
    geometry: Option<Geometry>,
    properties: Option<Map<String, Value>>,
    index: usize,
    what: &str,
) -> Result<Feature> {
    let mut rings = Vec::new();
    if let Some(g) = geometry {
        push_rings(g, &mut rings).map_err(|m| invalid(what, format!("elemento {index}: {m}")))?;
    }
    for r in &rings {
        if r.iter().any(|p| !(p.0.is_finite() && p.1.is_finite())) {
            return Err(invalid(
                what,
                format!("elemento {index}: coordenada no finita"),
            ));
        }
    }
    Ok(Feature {
        id,
        properties: properties.unwrap_or_default(),
        rings,
    })
}

impl Layer {
    /// Lee un archivo GeoJSON.
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let f = File::open(path).map_err(|e| FloRastError::io(path, e))?;
        let doc: Doc = serde_json::from_reader(BufReader::new(f))
            .map_err(|e| invalid(&format!("GeoJSON '{}'", path.display()), e))?;
        Self::from_doc(doc, &format!("'{}'", path.display()))
    }

    /// Lee un GeoJSON desde texto.
    pub fn parse(text: &str) -> Result<Self> {
        let doc: Doc = serde_json::from_str(text).map_err(|e| invalid("GeoJSON", e))?;
        Self::from_doc(doc, "(texto)")
    }

    fn from_doc(doc: Doc, what: &str) -> Result<Self> {
        let crs = match &doc.crs {
            Some(v) if !v.is_null() => parse_crs(v, what)?,
            _ => Crs::Epsg(4326),
        };
        let features = match doc.kind.as_str() {
            "FeatureCollection" => doc
                .features
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(|(i, f)| feature(f.id, f.geometry, f.properties, i, what))
                .collect::<Result<Vec<_>>>()?,
            "Feature" => vec![feature(doc.id, doc.geometry, doc.properties, 0, what)?],
            k => {
                return Err(invalid(
                    &format!("GeoJSON {what}"),
                    format!("se esperaba un FeatureCollection o un Feature, no '{k}'"),
                ));
            }
        };
        Ok(Self { crs, features })
    }

    /// Memoria aproximada de las geometrías (bytes), para reservarla en el
    /// presupuesto del motor.
    pub fn geometry_bytes(&self) -> u64 {
        self.features
            .iter()
            .map(|f| {
                64 + f
                    .rings
                    .iter()
                    .map(|r| 24 + 16 * r.len() as u64)
                    .sum::<u64>()
            })
            .sum()
    }

    /// Rectángulo envolvente en longitud/latitud `[oeste, sur, este, norte]`
    /// (los vértices se transforman desde el CRS de la capa).
    pub fn lonlat_bounds(&self) -> Result<[f64; 4]> {
        let t = florast_warp::CrsTransform::new(self.crs, Crs::Epsg(4326))?;
        let mut b = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        let mut buf = Vec::new();
        for r in self.features.iter().flat_map(|f| &f.rings) {
            buf.clear();
            buf.extend_from_slice(r);
            t.apply(&mut buf);
            for &(x, y) in &buf {
                if x.is_nan() {
                    return Err(FloRastError::InvalidInput(
                        "un vértice del polígono no se puede llevar a longitud/latitud".into(),
                    ));
                }
                b = [b[0].min(x), b[1].min(y), b[2].max(x), b[3].max(y)];
            }
        }
        if b[0] > b[2] {
            return Err(FloRastError::InvalidInput(
                "la capa no tiene polígonos con área".into(),
            ));
        }
        Ok(b)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn reads_collection_with_holes_multipolygons_and_null() {
        let l = Layer::parse(
            r#"{"type":"FeatureCollection","features":[
              {"type":"Feature","id":7,"properties":{"name":"a"},"geometry":{"type":"Polygon",
                "coordinates":[[[0,0],[4,0],[4,4],[0,4],[0,0]],[[1,1],[2,1],[2,2],[1,1]]]}},
              {"type":"Feature","properties":null,"geometry":{"type":"MultiPolygon",
                "coordinates":[[[[0,0,9],[1,0,9],[1,1,9]]],[[[5,5],[6,5],[6,6],[5,5]]]]}},
              {"type":"Feature","properties":{"name":"vacío"},"geometry":null}
            ]}"#,
        )
        .unwrap();
        assert_eq!(l.crs, Crs::Epsg(4326));
        assert_eq!(l.features.len(), 3);
        assert_eq!(l.features[0].rings.len(), 2);
        assert_eq!(l.features[0].rings[0].len(), 4); // sin repetir el cierre
        assert_eq!(l.features[0].id, Some(Value::from(7)));
        assert_eq!(l.features[1].rings.len(), 2);
        assert_eq!(
            l.features[1].rings[0],
            vec![(0.0, 0.0), (1.0, 0.0), (1.0, 1.0)]
        );
        assert!(l.features[2].rings.is_empty());
    }

    #[test]
    fn legacy_crs_member() {
        for name in [
            "urn:ogc:def:crs:EPSG::32719",
            "EPSG:32719",
            "urn:ogc:def:crs:EPSG:6.6:32719",
        ] {
            let l = Layer::parse(&format!(
                r#"{{"type":"FeatureCollection","crs":{{"type":"name","properties":{{"name":"{name}"}}}},"features":[]}}"#
            ))
            .unwrap();
            assert_eq!(l.crs, Crs::Epsg(32719), "{name}");
        }
        let l = Layer::parse(
            r#"{"type":"FeatureCollection","crs":{"type":"name","properties":{"name":"urn:ogc:def:crs:OGC:1.3:CRS84"}},"features":[]}"#,
        )
        .unwrap();
        assert_eq!(l.crs, Crs::Epsg(4326));
    }

    #[test]
    fn clear_errors() {
        let e = Layer::parse(
            r#"{"type":"FeatureCollection","features":[{"type":"Feature","properties":{},"geometry":{"type":"Point","coordinates":[1,2]}}]}"#,
        )
        .unwrap_err();
        assert!(e.to_string().contains("solo se aceptan polígonos"), "{e}");
        let e = Layer::parse(r#"{"type":"Polygon","coordinates":[]}"#).unwrap_err();
        assert!(e.to_string().contains("FeatureCollection"), "{e}");
        let e = Layer::parse("{no es json").unwrap_err();
        assert!(matches!(e, FloRastError::InvalidInput(_)), "{e}");
    }
}
