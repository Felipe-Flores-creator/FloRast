# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Une tiles de ortomosaico de dron con `florast.mosaic` y compara con `gdalwarp`, midiendo la RAM.

Uso: .\\tests\\reference\\qgis-python.ps1 tests\\reference\\compare_drone_tiles.py CARPETA_CON_FLORAST CARPETA_TEMPORAL [LIMITE_MIB ...]

Cuatro tiles de 6000 × 6000 píxeles RGBA a 5 cm con 600 píxeles de traslape y un borde irregular
transparente, guardados de las formas en que suelen exportarse. La RAM es la memoria privada que
agrega todo el proceso (no solo lo que FloRast dice reservar).
"""

import ctypes
import os
import sys
import threading
import time
from ctypes import wintypes

sys.path.insert(0, sys.argv[1])
TMP = sys.argv[2]
LIMITS = [int(v) for v in sys.argv[3:]] or [256]
os.makedirs(TMP, exist_ok=True)

import numpy as np  # noqa: E402
from osgeo import gdal, osr  # noqa: E402

import florast  # noqa: E402

gdal.UseExceptions()
N, OVER, RES = 6000, 600, 0.05
FORMATS = {
    "franjas, LZW": ["COMPRESS=LZW", "PREDICTOR=2"],
    "franjas, sin comprimir": [],
    "franjas de 30 MiB, Deflate": ["COMPRESS=DEFLATE", "BLOCKYSIZE=1300"],
    "una sola franja, Deflate (se rechaza)": ["COMPRESS=DEFLATE", f"BLOCKYSIZE={N}"],
    "teselas, Deflate": ["TILED=YES", "COMPRESS=DEFLATE"],
    "teselas, JPEG RGBA": ["TILED=YES", "COMPRESS=JPEG"],
    "franjas, JPEG RGBA": ["COMPRESS=JPEG", "BLOCKYSIZE=16"],
}


class Counters(ctypes.Structure):
    _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD)] + [
        (n, ctypes.c_size_t) for n in ("peak_ws", "ws", "a", "b", "c", "d", "pagefile", "peak_pf", "private")]


_k = ctypes.windll.kernel32
_k.GetCurrentProcess.restype = wintypes.HANDLE
_k.K32GetProcessMemoryInfo.argtypes = [wintypes.HANDLE, ctypes.c_void_p, wintypes.DWORD]


def private():
    c = Counters()
    c.cb = ctypes.sizeof(c)
    assert _k.K32GetProcessMemoryInfo(_k.GetCurrentProcess(), ctypes.byref(c), c.cb)
    return c.private / 2**20


def tiles(name, opts):
    rng = np.random.default_rng(1)
    out = []
    for i in range(4):
        p = os.path.join(TMP, f"tile{i}.tif")
        ds = gdal.GetDriverByName("GTiff").Create(p, N, N, 4, gdal.GDT_Byte,
                                                  ["PHOTOMETRIC=RGB", "ALPHA=YES", *opts])
        step = N - OVER
        ds.SetGeoTransform((300000 + (i % 2) * step * RES, RES, 0, 6200000 - (i // 2) * step * RES, 0, -RES))
        s = osr.SpatialReference()
        s.ImportFromEPSG(32719)
        ds.SetProjection(s.ExportToWkt())
        edge = (40 + 30 * np.sin(np.arange(N) / 90)).astype(int)
        for r0 in range(0, N, 500):
            r, c = np.mgrid[r0:r0 + 500, 0:N]
            base = 120 + 60 * np.sin(r / 70 + i) * np.cos(c / 110)
            px = np.stack([base + 20 * b + rng.integers(0, 12, base.shape) for b in range(3)]
                          + [np.full(base.shape, 255)]).astype("uint8")
            px[:, (c < edge[r]) | (c >= N - edge[r])] = 0
            ds.WriteArray(px, 0, r0)
        ds = None
        out.append(p)
    return out


def run(name, files, limit):
    engine = florast.Engine(memory_mib=limit)
    out, ref = os.path.join(TMP, "mosaico.tif"), os.path.join(TMP, "ref.tif")
    gdal.SetCacheMax(1)
    before, peak, stop = private(), [0.0], threading.Event()

    def watch():
        while not stop.wait(0.005):
            peak[0] = max(peak[0], private())

    w = threading.Thread(target=watch)
    w.start()
    t = time.perf_counter()
    try:
        job = florast.mosaic(files, out, engine=engine)
        job.result()
    except florast.FloRastError as e:
        print(f"{name}, límite {limit} MiB: {type(e).__name__}: {e}")
        return
    finally:
        t = time.perf_counter() - t
        stop.set()
        w.join()
    gdal.SetCacheMax(256 << 20)
    g = gdal.Open(out)
    gt = g.GetGeoTransform()
    gdal.Warp(ref, files[::-1], resampleAlg="near", width=g.RasterXSize, height=g.RasterYSize,
              outputBounds=(gt[0], gt[3] + gt[5] * g.RasterYSize, gt[0] + gt[1] * g.RasterXSize, gt[3]),
              creationOptions=["TILED=YES"])
    r, diff, worst = gdal.Open(ref), 0, 0
    for y in range(0, g.RasterYSize, 1000):
        n = min(1000, g.RasterYSize - y)
        d = np.abs(g.ReadAsArray(0, y, g.RasterXSize, n).astype("i2") - r.ReadAsArray(0, y, g.RasterXSize, n))
        diff, worst = diff + int((d > 0).sum()), max(worst, int(d.max()))
    raw = 4 * N * N * 4 / 2**20
    print(f"{name}, límite {limit} MiB: salida {g.RasterXSize}×{g.RasterYSize}, entrada {raw:.0f} MiB sin comprimir, "
          f"RAM real +{peak[0] - before:.0f} MiB, {t:.1f} s, valores distintos de GDAL: "
          f"{100 * diff / (4 * g.RasterXSize * g.RasterYSize):.3f} % (máx. {worst}); "
          f"avisos: {job.warnings()}", flush=True)


for name, opts in FORMATS.items():
    f = tiles(name, opts)
    for limit in LIMITS:
        run(name, f, limit)
