# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Estadísticas zonales de FloRast frente a GDAL + NumPy y frente a QGIS.

Uso (con el Python de QGIS: GDAL, NumPy y qgis.analysis):
    .\\tests\\reference\\qgis-python.ps1 tests\\reference\\compare_zonal.py <carpeta_con_florast> <carpeta_de_trabajo>

Arma un caso sintético reproducible:
  - ráster COG Float32 de 2300×1700 px a 10 m en EPSG:32719, con franjas sin
    dato (NaN) y teselas de 512;
  - 300 polígonos (cóncavos, con agujeros, multipolígonos, que se solapan,
    que salen del ráster y uno fuera de todo), en dos versiones: en
    EPSG:32719 (miembro `crs`) y en longitud/latitud (RFC 7946).

Referencias:
  1. GDAL + NumPy: `gdal.RasterizeLayer` por polígono (regla del centro del
     píxel, la de FloRast) y estadísticas con NumPy (desviación poblacional).
  2. QGIS: `QgsZonalStatistics` (el algoritmo "Estadísticas de zona").

Comprueba: conteo idéntico y media, mínimo, máximo, suma y desviación con
error relativo < 1e-9. Informa también el tiempo y el pico de memoria del
motor de FloRast con un presupuesto chico. Sale con 0 solo si todo coincide
con GDAL + NumPy (la comparación con QGIS se informa aparte: QGIS excluye los
centros que caen exactamente sobre un borde).
"""

import json
import math
import os
import sys
import time

import numpy as np
from osgeo import gdal, ogr, osr

gdal.UseExceptions()

site, work = sys.argv[1], sys.argv[2]
sys.path.insert(0, site)
import florast  # noqa: E402

os.makedirs(work, exist_ok=True)
W, H, RES = 2300, 1700, 10.0
X0, Y0 = 300_000.0, 6_220_000.0
EPSG = 32719
rng = np.random.default_rng(20261215)


# 1. Ráster.
def make_raster(path):
    rows, cols = np.mgrid[0:H, 0:W]
    v = (np.sin(rows / 37.0) * 3 + np.cos(cols / 23.0) * 2 + ((rows * 31 + cols * 17) % 1000) * 1e-3).astype(np.float32)
    v[((rows + 2 * cols) % 97) < 3] = np.nan
    v[600:640, :] = np.nan
    mem = gdal.GetDriverByName("MEM").Create("", W, H, 1, gdal.GDT_Float32)
    mem.SetGeoTransform((X0, RES, 0, Y0, 0, -RES))
    srs = osr.SpatialReference()
    srs.ImportFromEPSG(EPSG)
    mem.SetProjection(srs.ExportToWkt())
    b = mem.GetRasterBand(1)
    b.SetNoDataValue(float("nan"))
    b.WriteArray(v)
    gdal.Translate(path, mem, format="COG", creationOptions=["BLOCKSIZE=512", "COMPRESS=DEFLATE"])
    return v.astype(np.float64)


# 2. Polígonos (en UTM).
def star(cx, cy, r, k, jitter):
    a = np.sort(rng.uniform(0, 2 * math.pi, k))
    rr = r * (1 - jitter * rng.uniform(0, 1, k))
    return [(cx + x, cy + y) for x, y in zip(rr * np.cos(a), rr * np.sin(a))]


def make_polygons():
    feats = []
    for i in range(300):
        cx = X0 + rng.uniform(-800, W * RES + 800)
        cy = Y0 - rng.uniform(-800, H * RES + 800)
        r = rng.uniform(40, 2500)
        outer = star(cx, cy, r, int(rng.integers(5, 60)), 0.6)
        rings = [[outer]]
        if i % 5 == 0:  # agujero
            rings[0].append(star(cx, cy, r * 0.25, 8, 0.2)[::-1])
        if i % 7 == 0:  # multipolígono
            rings.append([star(cx + 2.2 * r, cy, r * 0.5, 12, 0.5)])
        feats.append(rings)
    feats.append([[star(X0 - 50_000, Y0 + 50_000, 300, 6, 0.1)]])  # fuera de todo
    return feats


def to_geojson(feats, path, transform=None, crs_member=True):
    out = []
    for i, polys in enumerate(feats):
        coords = []
        for poly in polys:
            rs = []
            for ring in poly:
                pts = [transform(x, y) if transform else (x, y) for x, y in ring]
                pts.append(pts[0])
                rs.append([[float(x), float(y)] for x, y in pts])
            coords.append(rs)
        out.append({"type": "Feature", "properties": {"zona": f"Z{i:03d}", "orden": i},
                    "geometry": {"type": "MultiPolygon", "coordinates": coords}})
    doc = {"type": "FeatureCollection", "features": out}
    if crs_member:
        doc["crs"] = {"type": "name", "properties": {"name": f"urn:ogc:def:crs:EPSG::{EPSG}"}}
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        json.dump(doc, f)


# 3. Referencia GDAL + NumPy.
def gdal_reference(values, geojson):
    ds = ogr.Open(geojson)
    lyr = ds.GetLayer(0)
    srs = osr.SpatialReference()
    srs.ImportFromEPSG(EPSG)
    res = []
    for feat in lyr:
        mem = gdal.GetDriverByName("MEM").Create("", W, H, 1, gdal.GDT_Byte)
        mem.SetGeoTransform((X0, RES, 0, Y0, 0, -RES))
        mem.SetProjection(srs.ExportToWkt())
        tmp = ogr.GetDriverByName("Memory").CreateDataSource("")
        tl = tmp.CreateLayer("z", lyr.GetSpatialRef(), ogr.wkbMultiPolygon)
        f2 = ogr.Feature(tl.GetLayerDefn())
        f2.SetGeometry(feat.GetGeometryRef().Clone())
        tl.CreateFeature(f2)
        gdal.RasterizeLayer(mem, [1], tl, burn_values=[1])
        m = mem.GetRasterBand(1).ReadAsArray().astype(bool)
        v = values[m]
        v = v[~np.isnan(v)]
        if v.size == 0:
            res.append((0, None, None, None, None, None))
        else:
            res.append((v.size, float(v.sum()), float(v.mean()), float(v.min()), float(v.max()), float(v.std())))
    return res


_APP = None


def qgis_reference(raster, geojson):
    global _APP
    qgis = os.environ.get("FLORAST_QGIS", r"C:\Program Files\QGIS 4.4.0")
    if os.path.join(qgis, r"apps\qgis\python") not in sys.path:
        sys.path.append(os.path.join(qgis, r"apps\qgis\python"))
    from qgis.analysis import QgsZonalStatistics
    from qgis.core import QgsApplication, QgsFeatureRequest, QgsRasterLayer, QgsVectorLayer

    if _APP is None:
        _APP = QgsApplication([], False)
        _APP.setPrefixPath(os.path.join(qgis, r"apps\qgis"), True)
        _APP.initQgis()
    rl = QgsRasterLayer(raster, "r")
    vl = QgsVectorLayer(geojson, "z", "ogr")
    mem = vl.materialize(QgsFeatureRequest())
    st = (QgsZonalStatistics.Count | QgsZonalStatistics.Sum | QgsZonalStatistics.Mean
          | QgsZonalStatistics.Min | QgsZonalStatistics.Max | QgsZonalStatistics.StDev)
    QgsZonalStatistics(mem, rl, "q_", 1, st).calculateStatistics(None)
    res = []
    for f in mem.getFeatures():
        n = f["q_count"]
        n = int(n) if n is not None else 0
        g = lambda k: (float(f[k]) if f[k] is not None else None)  # noqa: E731
        res.append((n, g("q_sum"), g("q_mean"), g("q_min"), g("q_max"), g("q_stdev")))
    return res


def run_florast(raster, geojson, out, memory_mib):
    eng = florast.Engine(memory_mib=memory_mib)
    t = time.perf_counter()
    job = florast.zonal_stats(raster, geojson, out, engine=eng)
    r = job.result()
    dt = time.perf_counter() - t
    rows = florast.read_zonal_csv(out)
    res = [(row["_count"], row["_sum"], row["_mean"], row["_min"], row["_max"], row["_stdev"]) for row in rows]
    return res, dt, eng, job.report(), r


def compare(name, got, ref):
    bad = 0
    worst = 0.0
    for i, (a, b) in enumerate(zip(got, ref)):
        if a[0] != b[0]:
            bad += 1
            if bad <= 5:
                print(f"  [{name}] polígono {i}: conteo {a[0]} vs {b[0]}")
            continue
        for x, y in zip(a[1:], b[1:]):
            if x is None or y is None:
                if (x is None) != (y is None):
                    bad += 1
                continue
            e = abs(x - y) / max(abs(y), 1.0)
            worst = max(worst, e)
            if e > 1e-9:
                bad += 1
    print(f"[{name}] {len(ref)} polígonos: {len(ref) - bad} coinciden, {bad} distintos; "
          f"error relativo máximo {worst:.2e}")
    return bad == 0 and len(got) == len(ref)


def main():
    raster = os.path.join(work, "valores.tif")
    values = make_raster(raster)
    feats = make_polygons()
    gj_utm = os.path.join(work, "zonas_utm.geojson")
    gj_ll = os.path.join(work, "zonas_lonlat.geojson")
    to_geojson(feats, gj_utm)
    src, dst = osr.SpatialReference(), osr.SpatialReference()
    src.ImportFromEPSG(EPSG)
    dst.ImportFromEPSG(4326)
    dst.SetAxisMappingStrategy(osr.OAMS_TRADITIONAL_GIS_ORDER)
    src.SetAxisMappingStrategy(osr.OAMS_TRADITIONAL_GIS_ORDER)
    ct = osr.CoordinateTransformation(src, dst)
    to_geojson(feats, gj_ll, transform=lambda x, y: ct.TransformPoint(x, y)[:2], crs_member=False)

    ok = True
    for label, gj in (("UTM", gj_utm), ("lon/lat", gj_ll)):
        print(f"--- polígonos en {label} ---")
        got, dt, eng, rep, _ = run_florast(raster, gj, os.path.join(work, f"stats_{label[:3]}.csv"), 64)
        print(f"FloRast: {dt:.2f} s; memoria pico {eng.memory_peak / 2**20:.1f} MiB de "
              f"{eng.memory_limit / 2**20:.0f} MiB; ventana leída {rep['window']}; "
              f"{rep['features_inside']}/{rep['features']} polígonos tocan el ráster")
        t = time.perf_counter()
        ref = gdal_reference(values, gj)
        print(f"GDAL + NumPy: {time.perf_counter() - t:.2f} s")
        ok &= compare(f"FloRast vs GDAL+NumPy, {label}", got, ref)
        t = time.perf_counter()
        q = qgis_reference(raster, gj)
        print(f"QGIS QgsZonalStatistics: {time.perf_counter() - t:.2f} s")
        compare(f"FloRast vs QGIS, {label}", got, q)
    print("RESULTADO:", "OK" if ok else "FALLA")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
