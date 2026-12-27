// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Índices espectrales como expresiones del grafo (se fusionan en un solo
//! recorrido por bloque).

use florast_core::Raster;

/// Diferencia normalizada `(a − b) / (a + b)`.
pub fn normalized_difference(a: &Raster, b: &Raster) -> Raster {
    (a - b) / (a + b)
}

/// NDVI = (NIR − Rojo) / (NIR + Rojo).
pub fn ndvi(nir: &Raster, red: &Raster) -> Raster {
    normalized_difference(nir, red)
}

/// NDWI (McFeeters, 1996) = (Verde − NIR) / (Verde + NIR).
pub fn ndwi(green: &Raster, nir: &Raster) -> Raster {
    normalized_difference(green, nir)
}

/// NBR = (NIR − SWIR2) / (NIR + SWIR2).
pub fn nbr(nir: &Raster, swir2: &Raster) -> Raster {
    normalized_difference(nir, swir2)
}

/// SAVI = 1,5 · (NIR − Rojo) / (NIR + Rojo + 0,5), con reflectancias en
/// `[0, 1]`.
pub fn savi(nir: &Raster, red: &Raster) -> Raster {
    1.5 * (nir - red) / (nir + red + 0.5)
}

/// EVI = 2,5 · (NIR − Rojo) / (NIR + 6 · Rojo − 7,5 · Azul + 1), con
/// reflectancias en `[0, 1]`.
pub fn evi(nir: &Raster, red: &Raster, blue: &Raster) -> Raster {
    2.5 * (nir - red) / (nir + 6.0 * red - 7.5 * blue + 1.0)
}
