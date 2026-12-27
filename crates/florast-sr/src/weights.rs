// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Lectura de pesos en formato safetensors (solo tensores `F32`).
//!
//! El formato es: 8 bytes con el largo de la cabecera (little-endian), la
//! cabecera en JSON y los datos. No contiene código ejecutable.

use std::collections::HashMap;

use florast_core::{FloRastError, Result};
use serde::Deserialize;

#[derive(Deserialize)]
struct Info {
    dtype: String,
    shape: Vec<usize>,
    data_offsets: [usize; 2],
}

/// Tensores de un archivo, por nombre: forma y valores.
pub struct Weights(HashMap<String, (Vec<usize>, Vec<f32>)>);

fn bad(detail: impl Into<String>) -> FloRastError {
    FloRastError::CorruptFile {
        url: "pesos del modelo".into(),
        detail: detail.into(),
    }
}

impl Weights {
    /// Interpreta un archivo safetensors completo.
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let (len, rest) = bytes
            .split_first_chunk::<8>()
            .ok_or_else(|| bad("archivo truncado"))?;
        let len = usize::try_from(u64::from_le_bytes(*len)).map_err(|_| bad("cabecera"))?;
        let (head, data) = rest
            .split_at_checked(len)
            .ok_or_else(|| bad("cabecera truncada"))?;
        let head: HashMap<String, serde_json::Value> =
            serde_json::from_slice(head).map_err(|e| bad(format!("cabecera: {e}")))?;
        let mut out = HashMap::new();
        for (name, v) in head {
            if name == "__metadata__" {
                continue;
            }
            let i: Info = serde_json::from_value(v).map_err(|e| bad(format!("{name}: {e}")))?;
            if i.dtype != "F32" {
                return Err(bad(format!("{name}: tipo {} no soportado", i.dtype)));
            }
            let raw = data
                .get(i.data_offsets[0]..i.data_offsets[1])
                .ok_or_else(|| bad(format!("{name}: datos truncados")))?;
            let n = i.shape.iter().try_fold(4usize, |a, &d| a.checked_mul(d));
            if n != Some(raw.len()) {
                return Err(bad(format!("{name}: tamaño distinto de su forma")));
            }
            let values: Vec<f32> = raw
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b))
                .collect();
            if values.iter().any(|v| !v.is_finite()) {
                return Err(bad(format!("{name}: valores no finitos")));
            }
            out.insert(name, (i.shape, values));
        }
        Ok(Self(out))
    }

    /// Saca el tensor `name`, que debe tener la forma `shape`.
    pub fn take(&mut self, name: &str, shape: &[usize]) -> Result<Vec<f32>> {
        let (s, v) = self
            .0
            .remove(name)
            .ok_or_else(|| bad(format!("falta el tensor {name}")))?;
        if s != shape {
            return Err(bad(format!("{name}: forma {s:?}, se esperaba {shape:?}")));
        }
        Ok(v)
    }
}
