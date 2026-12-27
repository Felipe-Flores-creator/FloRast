# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Compara `florast.mosaic` con `gdalwarp` y `florast.lidar_to_raster` con PDAL.

Uso: .\\tests\\reference\\qgis-python.ps1 tests\\reference\\compare_mosaic_lidar.py CARPETA_CON_FLORAST CARPETA_TEMPORAL [nube.las ...]

PDAL es el `pdal.exe` de QGIS. Escribe las entradas sintéticas con GDAL.
"""

import json
import os
import subprocess
import sys
import time

sys.path.insert(0, sys.argv[1])
TMP = sys.argv[2]
CLOUDS = sys.argv[3:]
os.makedirs(TMP, exist_ok=True)

import numpy as np  # noqa: E402
from osgeo import gdal, osr  # noqa: E402

import florast  # noqa: E402

gdal.UseExceptions()
PDAL = os.path.join(os.environ["PATH"].split(";")[0], "pdal.exe")
ENGINE = florast.Engine(memory_mib=64)


def path(n):
    return os.path.join(TMP, n)


def make(name, arr, x, y, res, epsg, nodata=None, alpha=False, opts=()):
    b, h, w = arr.shape
    o = ["TILED=YES", "COMPRESS=DEFLATE", *opts] + (["ALPHA=YES"] if alpha else [])
    code = {"uint8": gdal.GDT_Byte, "int16": gdal.GDT_Int16, "float32": gdal.GDT_Float32}
    ds = gdal.GetDriverByName("GTiff").Create(path(name), w, h, b, code[arr.dtype.name], o)
    ds.SetGeoTransform((x, res, 0, y, 0, -res))
    s = osr.SpatialReference()
    s.ImportFromEPSG(epsg)
    ds.SetProjection(s.ExportToWkt())
    for i in range(b):
        if nodata is not None:
            ds.GetRasterBand(i + 1).SetNoDataValue(nodata)
        ds.GetRasterBand(i + 1).WriteArray(arr[i])
    ds = None
    return path(name)


def terrain(n, seed, dtype):
    r, c = np.mgrid[0:n, 0:n]
    v = 800 + 300 * np.sin((r + seed * 40) / 37) * np.cos((c + seed * 90) / 53) + seed * 10
    return v.astype(dtype)[None]


def compare(title, out, ref, tol=0.0, nodata=None):
    """Compara dos rásters en la misma grilla. `nodata`: el de la referencia,
    si no lo declara."""
    a, b = gdal.Open(out), gdal.Open(ref)
    assert (a.RasterXSize, a.RasterYSize) == (b.RasterXSize, b.RasterYSize), (
        title, a.RasterXSize, a.RasterYSize, b.RasterXSize, b.RasterYSize)
    assert np.allclose(a.GetGeoTransform(), b.GetGeoTransform(), atol=1e-6), title
    x, y = a.ReadAsArray().astype("f8"), b.ReadAsArray().astype("f8")
    na, nb = a.GetRasterBand(1).GetNoDataValue(), b.GetRasterBand(1).GetNoDataValue()
    nb = nodata if nb is None else nb
    inv = lambda v, nd: np.isnan(v) if nd is None or np.isnan(nd) else (v == nd) | np.isnan(v)
    ix, iy = inv(x, na), inv(y, nb)
    both = ~ix & ~iy
    d = np.abs(x - y)[both]
    print(f"{title}: {x.size} valores, {both.sum()} con dato en ambos; "
          f"iguales {100 * np.mean(d <= tol):.4f} %, dif. máx. {d.max() if d.size else 0:.6g}; "
          f"sin dato distinto en {(ix != iy).sum()}")
    return d, ix, iy


def mosaic(title, files, gdal_opts, tol=0.0, ref_nodata=None, **kw):
    out, ref = path("out.tif"), path("ref.tif")
    t = time.perf_counter()
    job = florast.mosaic(files, out, engine=ENGINE, **kw)
    job.result()
    t = time.perf_counter() - t
    g = gdal.Open(out)
    gt = g.GetGeoTransform()
    bounds = (gt[0], gt[3] + gt[5] * g.RasterYSize, gt[0] + gt[1] * g.RasterXSize, gt[3])
    # gdalwarp: gana el último, así que se invierte la lista.
    r = gdal.Warp(ref, files[::-1], outputBounds=bounds, width=g.RasterXSize,
                  height=g.RasterYSize, dstSRS=g.GetProjection(), **gdal_opts)
    del r
    for w in job.warnings():
        print("   aviso:", w)
    print(f"   {g.RasterXSize}×{g.RasterYSize}, {t:.2f} s, pico {ENGINE.memory_peak / 2**20:.0f} MiB")
    g = None
    return compare(title, out, ref, tol, ref_nodata)


def mosaics():
    x, y = 300000.0, 6200000.0
    dem = []
    for i in range(6):
        a = terrain(700, i, "float32")
        a[0, 100:160, 200:280] = -9999
        dem.append(make(f"dem{i}.tif", a, x + (i % 3) * 6000, y - (i // 3) * 6000, 10, 32719, -9999))
    mosaic("DEM en la misma grilla", dem, dict(resampleAlg="near"))
    mixed = [dem[0], make("z18.tif", terrain(700, 8, "float32"), x + 530000, y - 3000, 10, 32718, -9999)]
    for alg in ("nearest", "bilinear", "cubic"):
        mosaic(f"DEM en dos zonas UTM, {alg}", mixed,
               dict(resampleAlg={"nearest": "near"}.get(alg, alg)), tol=0.01, resampling=alg)
        mosaic(f"  ídem contra gdalwarp exacto (-et 0), {alg}", mixed,
               dict(resampleAlg={"nearest": "near"}.get(alg, alg), errorThreshold=0), tol=0.01,
               resampling=alg)
    rng = np.random.default_rng(3)
    rgba = []
    for i in range(2):
        a = rng.integers(1, 255, (4, 600, 600), dtype="uint8")
        r, c = np.mgrid[0:600, 0:600]
        off = np.abs(r - 300) + np.abs(c - 300) > 300
        a[3] = 255
        a[:, off] = 0
        rgba.append(make(f"dron{i}.tif", a, x + i * 30, y, 0.1, 32719, alpha=True,
                         opts=["PHOTOMETRIC=RGB"]))
    mosaic("Dron RGBA (rombos con bordes transparentes)", rgba, dict(resampleAlg="near"),
           ref_nodata=0)


def lidar(cloud):
    info = json.loads(subprocess.run([PDAL, "info", "--summary", cloud], capture_output=True,
                                     check=True, text=True).stdout)["summary"]
    b = info["bounds"]
    print(f"{os.path.basename(cloud)}: {info['num_points']} puntos")
    res = 10.0
    for stat, classes in (("max", None), ("min", None), ("mean", None), ("count", None), ("mean", [2])):
        out, ref = path("l.tif"), path("lref.tif")
        t = time.perf_counter()
        job = florast.lidar_to_raster([cloud], out, resolution=res, statistic=stat,
                                      classes=classes, engine=ENGINE)
        job.result()
        t = time.perf_counter() - t
        rep = job.report()
        g = gdal.Open(out)
        gt, w, h = g.GetGeoTransform(), g.RasterXSize, g.RasterYSize
        g = None
        expr = " || ".join(f"Classification == {c}" for c in classes) if classes else \
            "Classification != 7 && Classification != 18"
        pipe = [cloud, {"type": "filters.expression", "expression": expr},
                {"type": "writers.gdal", "filename": ref, "resolution": res, "binmode": True,
                 "output_type": stat, "data_type": "float64", "origin_x": gt[0],
                 "origin_y": gt[3] - res * h, "width": w, "height": h, "nodata": -9999}]
        subprocess.run([PDAL, "pipeline", "--stdin"], input=json.dumps(pipe), text=True,
                       check=True, capture_output=True)
        d, ix, iy = compare(f"  {stat}{classes or ''} ({t:.2f} s, usados {rep['points_used']}, "
                            f"EPSG {rep['epsg']})", out, ref, tol=1e-3)
    print("  avisos:", job.warnings(), "clases:", rep["classes"], "bounds", b["minx"], b["maxy"])


def synthetic_cloud(n, on_lines):
    """Nube LAZ 1.4 (formato 6, WKT) de PDAL: puntos al azar en desorden.

    Con `on_lines`, cerca de 1 de cada 1000 puntos cae justo en una línea
    horizontal entre celdas: PDAL lo pone en la de arriba y FloRast en la de
    abajo (convención de píxel de GDAL). Sin ellos deben coincidir en todo."""
    out = path("pdal_lineas.laz" if on_lines else "pdal.laz")
    pipe = [{"type": "readers.faux", "mode": "uniform", "count": n,
             "bounds": "([300000,303000],[6198000,6200000],[100,900])"},
            {"type": "filters.assign", "value": [
                "Classification = 1", "Classification = 2 WHERE Z < 400",
                "Classification = 7 WHERE Z < 110"]},
            {"type": "writers.las", "filename": out, "minor_version": 4, "dataformat_id": 6,
             "a_srs": "EPSG:32719", "compression": "laszip", "scale_x": 0.01, "scale_y": 0.01,
             "scale_z": 0.01, "offset_x": 300000, "offset_y": 6198000 if on_lines else 6198000.005}]
    subprocess.run([PDAL, "pipeline", "--stdin"], input=json.dumps(pipe), text=True, check=True)
    return out


mosaics()
for c in [*CLOUDS, synthetic_cloud(3_000_000, True), synthetic_cloud(3_000_000, False)]:
    lidar(c)
