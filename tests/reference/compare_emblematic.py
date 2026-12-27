# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Referencia independiente del caso emblemático (GDAL + numpy).

Uso (Python de QGIS): compare_emblematic.py <salida_florast.tif>

Lee `<salida>.items.json` (escrito por `emblematic`): grilla y, por día solar,
las escenas usadas. Para cada día y banda reproyecta con `gdalwarp -et 0`
(rojo y NIR bilineal, SCL vecino más cercano) a la misma grilla, en el mismo
orden de prioridad (gana la escena adquirida primero; en gdalwarp gana la
última de la lista, por eso se invierte), y calcula NDVI enmascarado por SCL {0, 1, 3, 8, 9, 10} y su mediana
con `numpy.nanmedian`. Compara con la salida de FloRast.
"""
import json
import sys
import time

import numpy as np
from osgeo import gdal

gdal.UseExceptions()
gdal.SetConfigOption("GDAL_HTTP_USERAGENT", "florast-dev-check")
gdal.SetConfigOption("GDAL_DISABLE_READDIR_ON_OPEN", "EMPTY_DIR")
gdal.SetConfigOption("GDAL_HTTP_MAX_RETRY", "5")

EXCLUDE = [0, 1, 3, 8, 9, 10]


def warp(urls, m, alg):
    t = m["transform"]
    w, h = m["width"], m["height"]
    ds = gdal.Warp(
        "/vsimem/w.tif",
        ["/vsicurl/" + u for u in reversed(urls)],
        dstSRS=f"EPSG:{m['epsg']}",
        outputBounds=(t[0], t[3] + h * t[5], t[0] + w * t[1], t[3]),
        xRes=t[1],
        yRes=-t[5],
        resampleAlg=alg,
        errorThreshold=0,
        multithread=True,
    )
    a = ds.GetRasterBand(1).ReadAsArray().astype(np.float64)
    gdal.Unlink("/vsimem/w.tif")
    return a


def phys(urls, m, alg):
    a = warp(urls, m, alg)
    src = gdal.Open("/vsicurl/" + urls[0])
    b = src.GetRasterBand(1)
    scale, offset = b.GetScale() or 1.0, b.GetOffset() or 0.0
    nd = b.GetNoDataValue()
    out = a * scale + offset
    out[a == (0 if nd is None else nd)] = np.nan
    return out


def main():
    out = sys.argv[1]
    m = json.load(open(out + ".items.json", encoding="utf-8"))
    t0 = time.time()
    series = []
    for day in m["days"]:
        sc = sorted(day["scenes"], key=lambda s: s["order"])
        nir = phys([s["nir"] for s in sc], m, "bilinear")
        red = phys([s["red"] for s in sc], m, "bilinear")
        scl = warp([s["scl"] for s in sc], m, "near")
        with np.errstate(invalid="ignore", divide="ignore"):
            v = (nir - red) / (nir + red)
        v[~np.isfinite(v)] = np.nan
        v[np.isin(scl, EXCLUDE)] = np.nan
        series.append(v)
        print(f"  {day['day']}: {len(sc)} escenas, válidos {np.isfinite(v).mean() * 100:.1f} %", flush=True)
    with np.errstate(all="ignore"):
        import warnings

        warnings.simplefilter("ignore", RuntimeWarning)
        ref = np.nanmedian(np.stack(series), axis=0).astype(np.float32)
    print(f"referencia: {len(series)} días en {time.time() - t0:.1f} s")
    gds = gdal.Open(out)
    got = gds.GetRasterBand(1).ReadAsArray()
    vr, vg = np.isfinite(ref), np.isfinite(got)
    both = vr & vg
    d = np.abs(ref[both].astype(np.float64) - got[both])
    print(
        f"píxeles {ref.size}: válidos ref {int(vr.sum())}, florast {int(vg.sum())}, máscara distinta {int((vr != vg).sum())}; "
        f"iguales {int((d == 0).sum())}/{int(both.sum())} ({100 * np.mean(d == 0):.3f} %); "
        f"|dif| p99 {np.percentile(d, 99):.2e}, p99.9 {np.percentile(d, 99.9):.2e}, máx {d.max():.2e}"
    )
    # Las diferencias vienen de ±1 DN de la reproyección bilineal (redondeo):
    # se cuantifican en unidades de NDVI.
    print(f"|dif| > 1e-3: {int((d > 1e-3).sum())}; > 1e-2: {int((d > 1e-2).sum())}")


if __name__ == "__main__":
    main()
