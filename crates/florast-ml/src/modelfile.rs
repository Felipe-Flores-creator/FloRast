// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Metadatos de un modelo guardados dentro de su archivo safetensors.
//!
//! El formato safetensors empieza con 8 bytes (largo `n` de la cabecera, en
//! little-endian) y `n` bytes de JSON. Ese JSON admite un objeto
//! `__metadata__` de textos; FloRast guarda ahí, bajo la clave `"florast"`,
//! un JSON con todo lo necesario para usar el modelo sin adivinar nada:
//! arquitectura, bandas, normalización, clases, tamaño de píxel y versión.
//! Se lee solo la cabecera, nunca los pesos.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use florast_core::{FloRastError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::features::FeatureSet;

/// Cabecera máxima que se acepta (bytes).
const MAX_HEADER: u64 = 16 * 1024 * 1024;

/// Descripción de un modelo FloRast.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// Arquitectura: `"unet"` (U-Net simple, usa `base` y `depth`),
    /// `"resunet"` (U-Net con encoder ResNet, usa `resnet`), `"retinanet"`
    /// (detector de cajas, usa `min_size`) o `"random_forest"` y
    /// `"svm"` (usan `classic`).
    pub arch: String,
    /// Versión del formato de metadatos (hoy 1).
    pub version: u32,
    /// Bandas de entrada.
    pub in_channels: usize,
    /// Nombres de las clases (la clase `k` de la salida es `classes[k]`).
    pub classes: Vec<String>,
    /// Canales del primer nivel (U-Net simple).
    #[serde(default)]
    pub base: usize,
    /// Profundidad (U-Net simple).
    #[serde(default)]
    pub depth: usize,
    /// Encoder ResNet (18 o 34) de `"resunet"`.
    #[serde(default)]
    pub resnet: Option<usize>,
    /// Media de cada banda, en las unidades del ráster de entrada.
    pub mean: Vec<f32>,
    /// Desviación estándar de cada banda.
    pub std: Vec<f32>,
    /// Tamaño de píxel con que se entrenó (metros), si se conoce.
    #[serde(default)]
    pub pixel_size: Option<f64>,
    /// Tesela recomendada (píxeles).
    #[serde(default)]
    pub tile: Option<usize>,
    /// Lado menor al que el detector lleva cada parche (`"retinanet"`).
    #[serde(default)]
    pub min_size: Option<usize>,
    /// Lo propio de un modelo clásico.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub classic: Option<ClassicInfo>,
}

/// Lo que necesita un modelo clásico además de lo común.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClassicInfo {
    /// Variables de cada píxel, en orden.
    pub features: FeatureSet,
    /// Parámetros con que se entrenó (informativos).
    #[serde(default)]
    pub params: Map<String, Value>,
}

fn invalid(path: &Path, msg: impl std::fmt::Display) -> FloRastError {
    FloRastError::InvalidInput(format!("modelo '{}': {msg}", path.display()))
}

impl ModelInfo {
    /// Lee los metadatos de `path`.
    pub fn read(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let mut f = File::open(path).map_err(|e| FloRastError::io(path, e))?;
        let mut len = [0u8; 8];
        f.read_exact(&mut len)
            .map_err(|e| FloRastError::io(path, e))?;
        let n = u64::from_le_bytes(len);
        if n == 0 || n > MAX_HEADER {
            return Err(invalid(path, format!("cabecera safetensors de {n} bytes")));
        }
        let mut head = Vec::new();
        f.take(n)
            .read_to_end(&mut head)
            .map_err(|e| FloRastError::io(path, e))?;
        Self::from_header(&head).map_err(|m| invalid(path, m))
    }

    /// Lee los metadatos desde el JSON de la cabecera.
    fn from_header(head: &[u8]) -> std::result::Result<Self, String> {
        let v: Value = serde_json::from_slice(head).map_err(|e| format!("cabecera JSON: {e}"))?;
        let text = v
            .get("__metadata__")
            .and_then(|m| m.get("florast"))
            .and_then(Value::as_str)
            .ok_or("no tiene metadatos FloRast (__metadata__.florast)")?;
        let info: ModelInfo =
            serde_json::from_str(text).map_err(|e| format!("metadatos FloRast: {e}"))?;
        info.check()?;
        Ok(info)
    }

    fn check(&self) -> std::result::Result<(), String> {
        if self.version != 1 {
            return Err(format!("versión de metadatos {} desconocida", self.version));
        }
        match (self.arch.as_str(), self.resnet) {
            ("unet", _) => {}
            ("retinanet", _) => {}
            ("random_forest" | "svm", _) => match &self.classic {
                Some(c) if c.features.bands() == self.in_channels => {}
                _ => return Err("no describe las variables de sus bandas".into()),
            },
            ("resunet", Some(18 | 34)) => {}
            ("resunet", r) => return Err(format!("encoder ResNet {r:?} no soportado (18 o 34)")),
            (a, _) => return Err(format!("arquitectura '{a}' no soportada")),
        }
        if self.mean.len() != self.in_channels || self.std.len() != self.in_channels {
            return Err("debe haber una media y una desviación por banda".into());
        }
        // Un detector no tiene clase "fondo".
        let least = if self.arch == "retinanet" { 1 } else { 2 };
        if self.classes.len() < least {
            return Err(format!("se necesitan al menos {least} clases"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn header(meta: &str) -> Vec<u8> {
        let inner = serde_json::to_string(meta).unwrap();
        format!(r#"{{"__metadata__":{{"florast":{inner}}},"w":{{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}}}"#)
            .into_bytes()
    }

    #[test]
    fn reads_metadata_from_header() {
        let m = r#"{"arch":"unet","version":1,"in_channels":3,"classes":["fondo","maleza"],
            "base":16,"depth":3,"mean":[0.4,0.4,0.4],"std":[0.2,0.2,0.2],"pixel_size":0.05}"#;
        let info = ModelInfo::from_header(&header(m)).unwrap();
        assert_eq!(info.classes, ["fondo", "maleza"]);
        assert_eq!(info.pixel_size, Some(0.05));
        assert_eq!(info.tile, None);

        let dir = std::env::temp_dir().join(format!("florast-ml-meta-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("m.safetensors");
        let h = header(m);
        let mut bytes = (h.len() as u64).to_le_bytes().to_vec();
        bytes.extend_from_slice(&h);
        bytes.extend_from_slice(&[0, 0, 0, 0]);
        std::fs::write(&p, bytes).unwrap();
        assert_eq!(ModelInfo::read(&p).unwrap(), info);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_incomplete_metadata() {
        let bad = r#"{"arch":"unet","version":1,"in_channels":3,"classes":["a","b"],
            "base":16,"depth":3,"mean":[0.4],"std":[0.2,0.2,0.2]}"#;
        assert!(ModelInfo::from_header(&header(bad)).is_err());
        assert!(ModelInfo::from_header(br#"{"w":{}}"#).is_err());
    }
}
