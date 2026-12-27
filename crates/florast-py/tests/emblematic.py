# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Caso emblemático desde Python (criterio de aceptación de la Fase 4,
cerrado en la Fase 5).

Uso: python -I -X utf8 tests/emblematic.py <carpeta_con_florast> <salida.tif>
        <presupuesto_MiB> <oeste> <sur> <este> <norte> [referencia.tif]

Lanza la composición (NDVI enmascarado con SCL, mediana del verano
2025-12-01 → 2026-02-28) con un motor de presupuesto fijo, sondea el
progreso como lo haría QGIS (`wait(0.1)` + `progress()`), y al final informa
el pico de memoria reservada. Si se da una referencia (p. ej. la salida del
binario `emblematic`, ya comparada contra GDAL+NumPy y odc-stac), compara
los píxeles con GDAL (Python de QGIS).
"""

import json
import sys
import time

sys.path.insert(0, sys.argv[1])
import florast  # noqa: E402

if sys.platform == "win32":
    # Evita que Windows entre en espera por inactividad mientras corre la
    # prueba (solo este proceso, mientras viva; no cambia la configuración de
    # energía). Una espera corta la red y la corrida termina en NetworkError.
    import ctypes

    ES_CONTINUOUS, ES_SYSTEM_REQUIRED = 0x80000000, 0x00000001
    ctypes.windll.kernel32.SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED)

out = sys.argv[2]
budget = int(sys.argv[3])
bbox = tuple(float(v) for v in sys.argv[4:8])
ref = sys.argv[8] if len(sys.argv) > 8 else None

engine = florast.Engine(memory_mib=budget)
t0 = time.perf_counter()
job = florast.composite(
    bbox,
    "2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
    out,
    utm_zone=19,
    engine=engine,
)
print(f"lanzado en {(time.perf_counter() - t0) * 1000:.1f} ms: {job!r}")
stage = None
last = 0.0
while not job.wait(0.1):
    p = job.progress()
    now = time.perf_counter() - t0
    if p["stage"] != stage or now - last > 30:
        print(
            f"[{now:7.1f} s] {p['stage']}: {p['blocks_done']}/{p['blocks_total']}"
            f" ({p['fraction'] * 100:.0f} %)"
        )
        stage, last = p["stage"], now
r = job.result()
rep = job.report()
with open(out + ".items.json", "w", encoding="utf-8", newline="\n") as f:
    json.dump(json.loads(rep["manifest"]), f, indent=2)
print(f"resultado: {r['path']} ({r['blocks']} bloques, {r['elapsed']:.1f} s)")
print(
    f"stac: {rep['items']} ítems, {len(rep['days'])} días; grilla EPSG:{rep['epsg']}"
    f" {rep['width']}×{rep['height']}; leídos {rep['bytes_read'] / 2**20:.1f} MiB"
    f" en {rep['requests']} pedidos; avisos: {len(rep['warnings'])}"
)
peak = engine.memory_peak
print(
    f"memoria: presupuesto {budget} MiB; pico reservado {peak / 2**20:.1f} MiB"
    f" ({'dentro' if peak <= engine.memory_limit else 'FUERA'} del presupuesto)"
)
assert peak <= engine.memory_limit

if ref:
    import numpy as np
    from osgeo import gdal

    gdal.UseExceptions()
    a = gdal.Open(out)
    b = gdal.Open(ref)
    assert a.GetGeoTransform() == b.GetGeoTransform(), "georreferencia distinta"
    x = a.ReadAsArray()
    y = b.ReadAsArray()
    same = np.array_equal(x, y, equal_nan=True)
    print(f"contra {ref}: {'idéntico píxel a píxel' if same else 'DISTINTO'} ({x.shape})")
    assert same
