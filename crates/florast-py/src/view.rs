// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Ver un ráster por teselas desde Python: lo que usa el panel de etiquetado
//! (`python/florast/label.py`). Es interno, no API pública.

use std::sync::Arc;

use florast_core::{CancelToken, Crs, Engine as CoreEngine, FloRastError, SourceCtx};
use florast_io::{CogSource, Preview, StoreOptions};
use florast_warp::CrsTransform;
use pyo3::prelude::*;
use pyo3::types::PyBytes;

use crate::{Engine, default_engine, guard, to_py};

fn ctx(e: &CoreEngine) -> SourceCtx<'_> {
    SourceCtx {
        cache: e.tile_cache(),
        compute: e.compute(),
        budget: e.memory_budget(),
    }
}

/// Un ráster abierto para mostrarlo.
#[pyclass(frozen, module = "florast")]
pub struct RasterView {
    view: Preview,
    engine: Arc<CoreEngine>,
}

#[pymethods]
impl RasterView {
    /// Abre `raster` (ruta o URL): lee solo las cabeceras.
    #[new]
    #[pyo3(signature = (raster, engine=None))]
    fn new(py: Python<'_>, raster: String, engine: Option<&Bound<'_, Engine>>) -> PyResult<Self> {
        guard(|| {
            let engine = match engine {
                Some(e) => Arc::clone(&e.get().inner),
                None => default_engine(py)?,
            };
            let src = py
                .detach(|| {
                    engine
                        .io_handle()
                        .block_on(CogSource::open(&raster, &StoreOptions::default()))
                })
                .map_err(to_py)?;
            Ok(Self {
                view: Preview::new(src),
                engine,
            })
        })
    }

    /// `(ancho, alto)` en píxeles.
    #[getter]
    fn size(&self) -> (usize, usize) {
        (self.view.spec().width, self.view.spec().height)
    }

    /// Número de bandas.
    #[getter]
    fn bands(&self) -> usize {
        self.view.spec().bands
    }

    /// Banda alfa (desde 1), o `None`.
    #[getter]
    fn alpha(&self) -> Option<usize> {
        self.view.alpha_band().map(|b| b + 1)
    }

    /// `True` si la imagen es de 8 bits.
    #[getter]
    fn is_u8(&self) -> bool {
        self.view.spec().dtype == florast_core::DType::U8
    }

    /// Georreferencia, en el orden de GDAL.
    #[getter]
    fn transform(&self) -> [f64; 6] {
        self.view.spec().transform.0
    }

    /// Código EPSG, o `None` si el archivo no lo declara.
    #[getter]
    fn epsg(&self) -> Option<u32> {
        match self.view.spec().crs {
            Crs::Epsg(c) => Some(c),
            Crs::Unknown => None,
        }
    }

    /// Mayor nivel de alejamiento.
    #[getter]
    fn max_zoom(&self) -> u32 {
        self.view.max_zoom()
    }

    /// Overviews que se aprovechan para mostrarla.
    #[getter]
    fn overviews(&self) -> usize {
        self.view.overview_count()
    }

    /// Rango `(percentil 2, percentil 98)` de cada banda, de una muestra.
    fn ranges(&self, py: Python<'_>) -> PyResult<Vec<(f64, f64)>> {
        guard(|| {
            py.detach(|| {
                self.engine
                    .io_handle()
                    .block_on(self.view.ranges(&ctx(&self.engine), &CancelToken::new()))
            })
            .map_err(to_py)
        })
    }

    /// Tesela RGBA de 256 × 256. `bands` son tres bandas (desde 1) y `ranges`
    /// los valores que se ven negro y a pleno color en cada una.
    fn tile<'py>(
        &self,
        py: Python<'py>,
        z: u32,
        x: usize,
        y: usize,
        bands: [usize; 3],
        ranges: [(f64, f64); 3],
    ) -> PyResult<Bound<'py, PyBytes>> {
        guard(|| {
            if bands.contains(&0) {
                return Err(to_py(FloRastError::InvalidInput(
                    "las bandas se cuentan desde 1".into(),
                )));
            }
            let px = py
                .detach(|| {
                    self.engine.io_handle().block_on(self.view.tile(
                        (z, x, y),
                        bands.map(|b| b - 1),
                        ranges,
                        &ctx(&self.engine),
                        &CancelToken::new(),
                    ))
                })
                .map_err(to_py)?;
            Ok(PyBytes::new(py, &px))
        })
    }

    /// Lleva puntos de `epsg` al sistema de coordenadas del ráster. Los que
    /// no se pueden transformar vuelven como NaN.
    fn project(&self, points: Vec<(f64, f64)>, epsg: u32) -> PyResult<Vec<(f64, f64)>> {
        guard(|| {
            let mut points = points;
            CrsTransform::new(Crs::Epsg(epsg), self.view.spec().crs)
                .map_err(to_py)?
                .apply(&mut points);
            Ok(points)
        })
    }
}
