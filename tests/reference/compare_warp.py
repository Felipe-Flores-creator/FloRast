# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Compara una salida de `warp_ref` (FloRast) con gdalwarp sobre la misma grilla.

Uso (Python de QGIS): compare_warp.py <near|bilinear|cubic> <salida_florast.tif> <epsg> <res> <xmin> <ymax> <ancho> <alto> <et> <entradas...>

`et`: umbral de error de la aproximación de gdalwarp en píxeles (0 = exacto).
Las entradas se pasan a gdalwarp en orden inverso: en gdalwarp gana la última,
en FloRast la primera.
"""
import sys

import numpy as np
from osgeo import gdal

gdal.UseExceptions()
gdal.SetConfigOption("GDAL_HTTP_USERAGENT", "florast-dev-check")
gdal.SetConfigOption("GDAL_DISABLE_READDIR_ON_OPEN", "EMPTY_DIR")


def main():
    rs, out, epsg, res, xmin, ymax, w, h, et = sys.argv[1:10]
    inputs = ["/vsicurl/" + u if u.startswith("http") else u for u in sys.argv[10:]]
    res, xmin, ymax, w, h, et = float(res), float(xmin), float(ymax), int(w), int(h), float(et)
    ref = gdal.Warp(
        "/vsimem/ref.tif",
        list(reversed(inputs)),
        dstSRS=f"EPSG:{epsg}",
        outputBounds=(xmin, ymax - h * res, xmin + w * res, ymax),
        xRes=res,
        yRes=res,
        resampleAlg=rs,
        errorThreshold=et,
        multithread=True,
    )
    a = ref.GetRasterBand(1).ReadAsArray().astype(np.int64)
    nd = ref.GetRasterBand(1).GetNoDataValue()
    ds = gdal.Open(out)
    b = ds.GetRasterBand(1).ReadAsArray().astype(np.int64)
    assert ds.RasterXSize == ref.RasterXSize and ds.RasterYSize == ref.RasterYSize
    assert np.allclose(ds.GetGeoTransform(), ref.GetGeoTransform()), (ds.GetGeoTransform(), ref.GetGeoTransform())
    va, vb = a != nd, b != nd
    mask_diff = int(np.sum(va != vb))
    both = va & vb
    d = np.abs(a[both] - b[both])
    n = int(both.sum())
    print(
        f"{rs} (gdalwarp -et {et}): {w}×{h}; con dato: gdal {int(va.sum())}, florast {int(vb.sum())}; "
        f"máscara distinta {mask_diff}; iguales {int(np.sum(d == 0))}/{n} "
        f"({100 * np.mean(d == 0) if n else 100:.4f} %); |dif| ≤1: {int(np.sum(d <= 1))}; máx {int(d.max()) if n else 0}"
    )
    if n and d.max() > 0:
        p = np.percentile(d[d > 0], [50, 99]) if np.any(d > 0) else [0, 0]
        print(f"    entre los distintos: mediana {p[0]:.0f} DN, p99 {p[1]:.0f} DN")
    if mask_diff:
        ys, xs = np.nonzero(va != vb)
        print(f"    máscara distinta en filas {ys.min()}–{ys.max()}, columnas {xs.min()}–{xs.max()}")


if __name__ == "__main__":
    main()
