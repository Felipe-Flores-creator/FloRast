# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: GPL-2.0-or-later
"""Algoritmo "Estadísticas zonales (memoria acotada)" de FloRast dentro de
QGIS, frente al algoritmo nativo de QGIS (`native:zonalstatisticsfb`).

Uso (Windows, sin red):
    $env:FLORAST_QGIS = "C:\\Program Files\\QGIS 4.4.0"
    & "$env:FLORAST_QGIS\\apps\\Python312\\python.exe" -I -X utf8 qgis\\tests\\test_zonal_qgis.py <carpeta_con_florast> <ráster.tif> <polígonos.geojson>

(Con las variables de entorno de ``run.ps1``.) Corre el algoritmo de
FloRast en modo aislado y en proceso, con la capa de polígonos cargada en
QGIS, y compara cada campo con el de QGIS sobre los polígonos válidos.
Sale con 0 solo si todo coincide.
"""

import os
import sys
import time

QGIS = os.environ.get("FLORAST_QGIS", r"C:\Program Files\QGIS 4.4.0")
sys.path += [os.path.join(QGIS, r"apps\qgis\python"), os.path.join(QGIS, r"apps\qgis\python\plugins")]
for d in (r"bin", r"apps\qgis\bin", r"apps\qt6\bin"):
    if os.path.isdir(os.path.join(QGIS, d)):
        os.add_dll_directory(os.path.join(QGIS, d))
site, raster, zones = sys.argv[1:4]
sys.path.insert(0, site)
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

from qgis.core import (  # noqa: E402
    QgsApplication,
    QgsProcessingContext,
    QgsProcessingFeedback,
    QgsProject,
    QgsRasterLayer,
    QgsVectorLayer,
)

app = QgsApplication([], False)
app.setPrefixPath(os.path.join(QGIS, r"apps\qgis"), True)
app.initQgis()
from processing.core.Processing import Processing  # noqa: E402

Processing.initialize()
import processing  # noqa: E402
from florast_qgis.plugin import FloRastPlugin  # noqa: E402

plugin = FloRastPlugin()
plugin.initProcessing()
reg = QgsApplication.processingRegistry()
assert reg.algorithmById("florast:zonalstats") is not None, "no se registró florast:zonalstats"
comp = reg.algorithmById("florast:composite")
assert comp.parameterDefinition("AOI") is not None, "la composición no tiene el parámetro AOI"

rl = QgsRasterLayer(raster, "valores")
vl = QgsVectorLayer(zones, "zonas", "ogr")
assert rl.isValid() and vl.isValid()
QgsProject.instance().addMapLayers([rl, vl])

ctx = QgsProcessingContext()
ctx.setProject(QgsProject.instance())
fb = QgsProcessingFeedback()

t = time.perf_counter()
ref = processing.run(
    "native:zonalstatisticsfb",
    {"INPUT": vl, "INPUT_RASTER": rl, "RASTER_BAND": 1, "COLUMN_PREFIX": "_",
     "STATISTICS": [0, 1, 2, 4, 5, 6], "OUTPUT": "memory:"},
    context=ctx, feedback=fb,
)["OUTPUT"]
print(f"QGIS nativo: {time.perf_counter() - t:.2f} s")
ref_rows = {f["orden"]: f for f in ref.getFeatures()}
valid = {f["orden"] for f in vl.getFeatures() if f.geometry().isGeosValid()}

ok = True
for isolated in (True, False):
    t = time.perf_counter()
    out = processing.run(
        "florast:zonalstats",
        {"INPUT": rl, "BAND": 1, "ZONES": vl, "PREFIX": "_", "MEMORY_MIB": 64,
         "ISOLATED": isolated, "OUTPUT": "memory:"},
        context=ctx, feedback=fb,
    )["OUTPUT"]
    dt = time.perf_counter() - t
    n = bad = 0
    for f in out.getFeatures():
        k = f["orden"]
        if k not in valid:
            continue
        n += 1
        q = ref_rows[k]
        cnt_q = int(q["_count"] or 0)
        if int(f["_count"] or 0) != cnt_q:
            bad += 1
            print(f"  zona {k}: conteo {f['_count']} vs {cnt_q}")
            continue
        for a, b in (("_sum", "_sum"), ("_mean", "_mean"), ("_min", "_min"), ("_max", "_max"), ("_stdev", "_stdev")):
            x, y = f[a], q[b]
            if cnt_q == 0:
                continue
            if x is None or y is None or abs(float(x) - float(y)) > 1e-9 * max(abs(float(y)), 1.0):
                bad += 1
                print(f"  zona {k}: {a} {x} vs {y}")
                break
    mode = "aislado" if isolated else "en proceso"
    print(f"FloRast ({mode}): {dt:.2f} s; {n} polígonos válidos comparados, {bad} distintos; "
          f"campos de salida: {[fl.name() for fl in out.fields()]}")
    ok &= bad == 0 and n > 0

print("RESULTADO:", "OK" if ok else "FALLA")
app.exitQgis()
sys.exit(0 if ok else 1)
