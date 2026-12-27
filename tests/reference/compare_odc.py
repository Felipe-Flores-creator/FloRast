# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Compara el caso emblemático de FloRast con odc-stac.

Uso (un entorno con `odc-stac`, `pystac-client`, `rasterio`):
    compare_odc.py <salida_florast.tif>

Carga con `odc.stac.load` las mismas escenas (por id, de `<salida>.items.json`)
en la misma grilla (GeoBox con la transformación y el CRS de FloRast),
agrupadas por día solar, con rojo y NIR bilineal y SCL vecino más cercano;
aplica escala y desplazamiento de `raster:bands`, enmascara SCL
{0, 1, 3, 8, 9, 10} y calcula la mediana con `nanmedian`.
"""
import json
import sys
import time
import warnings

import numpy as np
import odc.stac
import pystac_client
import rasterio
from affine import Affine
from odc.geo.geobox import GeoBox

EXCLUDE = [0, 1, 3, 8, 9, 10]


def main():
    out = sys.argv[1]
    m = json.load(open(out + ".items.json", encoding="utf-8"))
    ids = sorted({s["id"] for d in m["days"] for s in d["scenes"]})
    t0 = time.time()
    cat = pystac_client.Client.open(
        "https://earth-search.aws.element84.com/v1", headers={"User-Agent": "florast-dev-check"}
    )
    items = list(cat.search(collections=["sentinel-2-c1-l2a"], ids=ids).items())
    assert len(items) == len(ids), (len(items), len(ids))
    t = m["transform"]
    gbox = GeoBox((m["height"], m["width"]), Affine(t[1], t[2], t[0], t[4], t[5], t[3]), f"EPSG:{m['epsg']}")
    with rasterio.Env(GDAL_HTTP_USERAGENT="florast-dev-check", GDAL_DISABLE_READDIR_ON_OPEN="EMPTY_DIR"):
        ds = odc.stac.load(
            items,
            bands=["red", "nir", "scl"],
            geobox=gbox,
            groupby="solar_day",
            resampling={"red": "bilinear", "nir": "bilinear", "scl": "nearest"},
            pool=8,
        )
    load_s = time.time() - t0

    def phys(name):
        rb = items[0].assets[name].extra_fields["raster:bands"][0]
        a = ds[name].values.astype(np.float64)
        v = a * rb.get("scale", 1.0) + rb.get("offset", 0.0)
        v[a == rb.get("nodata", 0)] = np.nan
        return v

    nir, red = phys("nir"), phys("red")
    with np.errstate(all="ignore"):
        ndvi = (nir - red) / (nir + red)
    ndvi[~np.isfinite(ndvi)] = np.nan
    ndvi[np.isin(ds["scl"].values, EXCLUDE)] = np.nan
    with warnings.catch_warnings():
        warnings.simplefilter("ignore", RuntimeWarning)
        ref = np.nanmedian(ndvi, axis=0).astype(np.float32)
    print(f"odc-stac: {len(items)} ítems, {ds.sizes['time']} días; carga {load_s:.1f} s")
    with rasterio.open(out) as f:
        got = f.read(1)
        assert f.transform.almost_equals(gbox.transform), (f.transform, gbox.transform)
    vr, vg = np.isfinite(ref), np.isfinite(got)
    both = vr & vg
    d = np.abs(ref[both].astype(np.float64) - got[both])
    print(
        f"píxeles {ref.size}: válidos odc {int(vr.sum())}, florast {int(vg.sum())}, máscara distinta {int((vr != vg).sum())}; "
        f"iguales {int((d == 0).sum())}/{int(both.sum())} ({100 * np.mean(d == 0):.3f} %); "
        f"|dif| p99 {np.percentile(d, 99):.2e}, p99.9 {np.percentile(d, 99.9):.2e}, máx {d.max():.2e}"
    )
    print(f"|dif| > 1e-3: {int((d > 1e-3).sum())}; > 1e-2: {int((d > 1e-2).sum())}")


if __name__ == "__main__":
    main()
