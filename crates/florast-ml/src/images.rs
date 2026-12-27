// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Imágenes con sus etiquetas: abrirlas y revisarlas antes de entrenar.
//! Lo comparten todos los modelos; no necesita redes neuronales.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use florast_core::{BlockSource, CancelToken, Crs, FloRastError, Result};
use florast_io::{CogSource, StoreOptions};
use florast_vector::Layer;

use crate::labels::{Labels, class_values};
use crate::split::Split;

/// Nombre de la clase 0.
pub(crate) const BACKGROUND: &str = "fondo";

/// Una imagen con sus etiquetas.
#[derive(Debug, Clone)]
pub struct FitImage {
    /// Ráster (ruta local o URL).
    pub raster: String,
    /// Polígonos etiquetados (GeoJSON).
    pub labels: PathBuf,
    /// División de la imagen entera; `None` = repartirla por bloques.
    pub split: Option<Split>,
}

pub(crate) fn invalid(m: impl Into<String>) -> FloRastError {
    FloRastError::InvalidInput(m.into())
}

/// Tamaño de píxel en metros, si se sabe que el sistema es UTM WGS 84.
pub(crate) fn pixel_metres(src: &dyn BlockSource) -> Option<f64> {
    match src.spec().crs {
        Crs::Epsg(32601..=32660 | 32701..=32760) => Some(src.spec().transform.0[1].abs()),
        _ => None,
    }
}

/// Imagen abierta con sus etiquetas.
pub(crate) type Source = (Arc<dyn BlockSource>, Labels);

/// Revisa que haya imágenes y que la división se indique en todas o en
/// ninguna. Devuelve en cuántas se indicó.
pub(crate) fn check_images(images: &[FitImage]) -> Result<usize> {
    let given = images.iter().filter(|i| i.split.is_some()).count();
    if images.is_empty() || (given != 0 && given != images.len()) {
        return Err(invalid(
            "se necesita al menos una imagen, y la división se indica en todas o en ninguna",
        ));
    }
    Ok(given)
}

/// Revisa que se pueda escribir el modelo en `output`.
pub(crate) fn check_output(output: &Path) -> Result<()> {
    let dir = output.parent().filter(|p| !p.as_os_str().is_empty());
    if output.is_dir() || dir.is_some_and(|d| !d.is_dir()) {
        return Err(invalid(format!(
            "no se puede escribir el modelo en '{}': la carpeta no existe o es una carpeta",
            output.display()
        )));
    }
    Ok(())
}

/// Abre los rásteres con sus etiquetas y devuelve también los nombres de las
/// clases (sin fondo): una sola lista, en orden alfabético, para todas las
/// imágenes. Sin `property` hay una clase, `"objeto"`.
pub(crate) fn open(
    images: &[FitImage],
    property: Option<&str>,
    rt: &tokio::runtime::Handle,
    cancel: &CancelToken,
) -> Result<(Vec<Source>, Vec<String>)> {
    let mut opened: Vec<(Arc<dyn BlockSource>, Layer)> = Vec::with_capacity(images.len());
    let mut names: Vec<String> = Vec::new();
    for im in images {
        cancel.check()?;
        let layer = Layer::read(&im.labels)?;
        if let Some(p) = property {
            names.extend(class_values(&layer, p)?);
        }
        let src = rt.block_on(CogSource::open(&im.raster, &StoreOptions::default()))?;
        opened.push((Arc::new(src), layer));
    }
    names.sort();
    names.dedup();
    let sources = opened
        .into_iter()
        .map(|(src, layer)| {
            let l = Labels::new(&layer, src.spec(), property, property.map(|_| &names[..]))?;
            Ok((src, l))
        })
        .collect::<Result<Vec<_>>>()?;
    let bands = sources.first().map_or(0, |(s, _)| s.spec().bands);
    if let Some((_, im)) = sources
        .iter()
        .zip(images)
        .find(|((s, _), _)| s.spec().bands != bands)
    {
        return Err(invalid(format!(
            "'{}' no tiene {bands} bandas, como la primera imagen",
            im.raster
        )));
    }
    if property.is_none() {
        names = vec!["objeto".into()];
    }
    Ok((sources, names))
}
