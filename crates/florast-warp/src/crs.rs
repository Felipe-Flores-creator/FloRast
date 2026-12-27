// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Transformaciones entre CRS (sobre `proj-core`).

use florast_core::{Crs, FloRastError, Result};

fn epsg(c: Crs, role: &str) -> Result<u32> {
    match c {
        Crs::Epsg(code) => Ok(code),
        Crs::Unknown => Err(FloRastError::Unsupported {
            what: format!("reproyectar un ráster de {role} sin CRS declarado"),
            suggestion: "use un archivo con CRS (GeoKeys con código EPSG)".into(),
        }),
    }
}

/// Transformación de coordenadas `from → to`. Identidad si los CRS coinciden.
#[derive(Debug, Clone)]
pub struct CrsTransform {
    inner: Option<proj_core::Transform>,
}

impl CrsTransform {
    /// Crea la transformación.
    pub fn new(from: Crs, to: Crs) -> Result<Self> {
        if from == to {
            return Ok(Self { inner: None });
        }
        let (a, b) = (epsg(from, "origen")?, epsg(to, "destino")?);
        let t =
            proj_core::Transform::new(&format!("EPSG:{a}"), &format!("EPSG:{b}")).map_err(|e| {
                FloRastError::Unsupported {
                    what: format!("la transformación EPSG:{a} → EPSG:{b}"),
                    suggestion: format!("CRS no soportado por proj-core ({e})"),
                }
            })?;
        Ok(Self { inner: Some(t) })
    }

    /// `true` si es la identidad.
    pub fn is_identity(&self) -> bool {
        self.inner.is_none()
    }

    /// Transforma los puntos en el lugar. Los que no se pueden transformar
    /// quedan como NaN.
    pub fn apply(&self, pts: &mut [(f64, f64)]) {
        let Some(t) = &self.inner else { return };
        match t.convert_batch(pts) {
            Ok(out) if out.len() == pts.len() => {
                for (p, o) in pts.iter_mut().zip(out) {
                    *p = o;
                }
            }
            // Algún punto falló: uno por uno, NaN los que fallan.
            _ => {
                for p in pts.iter_mut() {
                    *p = t.convert(*p).unwrap_or((f64::NAN, f64::NAN));
                }
            }
        }
        for p in pts.iter_mut() {
            if !(p.0.is_finite() && p.1.is_finite()) {
                *p = (f64::NAN, f64::NAN);
            }
        }
    }
}
