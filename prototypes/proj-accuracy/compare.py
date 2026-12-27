# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Compara proj-core y proj4rs contra pyproj (PROJ) usando el CSV de projtest."""
import csv
import math
import sys

import pyproj

rows = list(csv.DictReader(open(sys.argv[1], encoding="utf-8")))
t19 = pyproj.Transformer.from_crs(4326, 32719, always_xy=True)
t18 = pyproj.Transformer.from_crs(4326, 32718, always_xy=True)
t1819 = pyproj.Transformer.from_crs(32718, 32719, always_xy=True)
print("pyproj", pyproj.__version__, "PROJ", pyproj.proj_version_str, "puntos", len(rows))


def report(name, errs):
    errs = sorted(errs)
    p99 = errs[int(0.99 * (len(errs) - 1))]
    print(f"  {name:28s} máx={errs[-1]:.3e} m  p99={p99:.3e} m")


for lib in ("pc", "p4"):
    e19, e18, e1819, ert = [], [], [], []
    for r in rows:
        lon, lat = float(r["lon"]), float(r["lat"])
        x, y = t19.transform(lon, lat)
        e19.append(math.hypot(float(r[lib + "19x"]) - x, float(r[lib + "19y"]) - y))
        x, y = t18.transform(lon, lat)
        e18.append(math.hypot(float(r[lib + "18x"]) - x, float(r[lib + "18y"]) - y))
        # 32718→32719 desde las coordenadas 32718 que produjo la propia librería
        x, y = t1819.transform(float(r[lib + "18x"]), float(r[lib + "18y"]))
        e1819.append(math.hypot(float(r[lib + "1819x"]) - x, float(r[lib + "1819y"]) - y))
        # ida y vuelta 4326→32719→4326, en metros aproximados
        dlon = (float(r[lib + "rtlon"]) - lon) * 111320 * math.cos(math.radians(lat))
        dlat = (float(r[lib + "rtlat"]) - lat) * 110540
        ert.append(math.hypot(dlon, dlat))
    print({"pc": "proj-core 0.13.1", "p4": "proj4rs 0.3.1"}[lib])
    report("WGS84 → UTM 19S", e19)
    report("WGS84 → UTM 18S", e18)
    report("UTM 18S → UTM 19S", e1819)
    report("ida y vuelta 4326↔32719", ert)
