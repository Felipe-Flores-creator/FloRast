# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Compara una salida de `ops_ref` (FloRast) con NumPy/GDAL.

Uso (con el Python de QGIS: tests/reference/qgis-python.ps1):
    compare_ops.py <op> <salida_florast.tif> <col> <fila> <ancho> <alto> <entradas...>

Mismos argumentos que `ops_ref` (sin --memory/--tile). Lee las mismas
ventanas con GDAL (/vsicurl/ para URLs), calcula la referencia en float64 con
NumPy (o gdaldem para pendiente y orientación), la convierte al tipo de
salida y compara banda por banda: máscara de sin dato idéntica y diferencia
de valores dentro de la tolerancia de cada operación.
"""
import sys

import numpy as np
from osgeo import gdal

gdal.UseExceptions()
gdal.SetConfigOption("GDAL_HTTP_USERAGENT", "florast-dev-check")
gdal.SetConfigOption("GDAL_DISABLE_READDIR_ON_OPEN", "EMPTY_DIR")

SCL_EXCLUDE = [3, 8, 9, 10, 0, 1]


def path(p):
    return "/vsicurl/" + p if p.startswith("http") else p


def read(p, win, factor=1):
    """Ventana en unidades físicas, nodata → NaN; ampliada ×factor."""
    c, r, w, h = win
    ds = gdal.Open(path(p))
    b = ds.GetRasterBand(1)
    a = b.ReadAsArray(c // factor, r // factor, w // factor, h // factor).astype(np.float64)
    nd = b.GetNoDataValue()
    if nd is not None:
        a[a == nd] = np.nan
    scale, offset = b.GetScale() or 1.0, b.GetOffset() or 0.0
    if (scale, offset) != (1.0, 0.0):
        a = a * scale + offset
    if factor > 1:
        a = np.repeat(np.repeat(a, factor, 0), factor, 1)
    return a


def fin(a):
    a = np.asarray(a, dtype=np.float64)
    return np.where(np.isfinite(a), a, np.nan)


def nd(a, b):
    with np.errstate(all="ignore"):
        return fin(fin(a - b) / fin(a + b))


def moving(a, k, fn):
    pad = np.pad(a, k, constant_values=np.nan)
    v = np.lib.stride_tricks.sliding_window_view(pad, (2 * k + 1, 2 * k + 1))
    v = v.reshape(v.shape[0], v.shape[1], -1)
    with np.errstate(all="ignore"), __import__("warnings").catch_warnings():
        __import__("warnings").simplefilter("ignore")
        return fn(v, axis=2)


def gdaldem(mode, p, win, scale=1.0):
    c, r, w, h = win
    src = gdal.Translate("/vsimem/dem.tif", path(p), srcWin=[c, r, w, h])
    out = gdal.DEMProcessing("/vsimem/out.tif", src, mode, scale=scale, format="GTiff")
    b = out.GetRasterBand(1)
    a = b.ReadAsArray().astype(np.float64)
    a[a == b.GetNoDataValue()] = np.nan
    return [a]


def reference(op, win, inp):
    with np.errstate(all="ignore"):
        if op == "ndvi":
            return [nd(read(inp[0], win), read(inp[1], win))], 0.0
        if op == "ndwi":
            return [nd(read(inp[0], win), read(inp[1], win))], 0.0
        if op == "nbr":
            return [nd(read(inp[0], win), read(inp[1], win, 2))], 0.0
        if op == "evi":
            n, r, b = (read(x, win) for x in inp[:3])
            num = fin(2.5 * fin(n - r))
            den = fin(fin(fin(n + fin(6.0 * r)) - fin(7.5 * b)) + 1.0)
            return [fin(num / den)], 0.0
        if op == "reclass":
            a = read(inp[0], win)
            out = np.full(a.shape, np.nan)
            out[a < 0.05] = 1
            out[(a >= 0.05) & (a < 0.15)] = 2
            out[a >= 0.15] = 3
            return [out], 0.0
        if op in ("slope", "aspect"):
            scale = float(inp[1]) if op == "slope" else 1.0
            return gdaldem(op, inp[0], win, scale), None
        if op in ("mean", "min", "max"):
            k = int(inp[0])
            fn = {"mean": np.nanmean, "min": np.nanmin, "max": np.nanmax}[op]
            return [moving(read(inp[1], win), k, fn)], (1 if op == "mean" else 0)
        if op == "composite":
            series = []
            for i in range(0, len(inp), 3):
                v = nd(read(inp[i], win), read(inp[i + 1], win))
                scl = read(inp[i + 2], win, 2)
                v[np.isin(scl, SCL_EXCLUDE) | np.isnan(scl)] = np.nan
                series.append(v)
            s = np.stack(series)
            import warnings

            with warnings.catch_warnings():
                warnings.simplefilter("ignore")
                outs = [
                    np.nanmedian(s, axis=0),
                    np.nanmean(s, axis=0),
                    np.nanpercentile(s, 25, axis=0),
                    np.nanmin(s, axis=0),
                    np.nanmax(s, axis=0),
                    np.sum(~np.isnan(s), axis=0).astype(np.float64),
                ]
            # Tolerancia en ulp de f32 solo para la media (orden de suma).
            return outs, [0, 1, 0, 0, 0, 0]
    raise SystemExit(f"operación desconocida: {op}")


def ulps(a, b):
    """Distancia en ulp de f32 entre dos arreglos f32 finitos."""
    ia = a.view(np.int32).astype(np.int64)
    ib = b.view(np.int32).astype(np.int64)
    ia = np.where(ia < 0, -(ia & 0x7FFFFFFF), ia)
    ib = np.where(ib < 0, -(ib & 0x7FFFFFFF), ib)
    return np.abs(ia - ib)


def main():
    op, out = sys.argv[1], sys.argv[2]
    win = tuple(int(x) for x in sys.argv[3:7])
    inp = sys.argv[7:]
    refs, tol = reference(op, win, inp)
    ds = gdal.Open(out)
    ok = True
    for k, ref in enumerate(refs):
        b = ds.GetRasterBand(k + 1)
        got = b.ReadAsArray().astype(np.float64)
        ndv = b.GetNoDataValue()
        if ndv is not None and not np.isnan(ndv):
            got[got == ndv] = np.nan
        dt = gdal.GetDataTypeName(b.DataType)
        if dt == "Float32":
            ref32 = ref.astype(np.float32).astype(np.float64)
        else:
            ref32 = ref
        mg, mr = np.isnan(got), np.isnan(ref32)
        mask_diff = int(np.sum(mg != mr))
        both = ~mg & ~mr
        diff = np.abs(got[both] - ref32[both])
        maxd = float(diff.max()) if diff.size else 0.0
        exact = int(np.sum(diff == 0))
        t = tol[k] if isinstance(tol, list) else tol
        if dt == "Float32" and diff.size:
            u = ulps(got[both].astype(np.float32), ref32[both].astype(np.float32))
            maxu = int(u.max())
        else:
            maxu = 0
        if t is None:
            # Contra gdaldem: se informa, sin criterio fijo (ver diferencias).
            verdict = "informativo"
        else:
            good = mask_diff == 0 and maxu <= t and (dt == "Float32" or maxd == 0)
            ok &= good
            verdict = "OK" if good else "FALLA"
        print(
            f"{op} banda {k + 1}: {got.shape[1]}×{got.shape[0]} {dt}; válidos {int(both.sum())}; "
            f"máscara distinta {mask_diff}; iguales {exact}; máx |dif| {maxd:.3g}; "
            f"máx ulp {maxu}; tolerancia {t} ulp → {verdict}"
        )
        if t is None and diff.size:
            p = np.percentile(diff, [50, 99, 99.9])
            print(f"    |dif| p50 {p[0]:.3g}, p99 {p[1]:.3g}, p99.9 {p[2]:.3g}; "
                  f">1e-3: {int(np.sum(diff > 1e-3))}")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
