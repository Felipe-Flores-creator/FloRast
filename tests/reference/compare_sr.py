# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Superresolución contra interpolación cúbica, con verdad conocida.

1. Escena real de Sentinel-2 (protocolo de Wald): se degradan las bandas
   (promedio), se reconstruyen y se comparan con las originales.
     - 20 m -> 40 m -> 20 m, guiado por 10 m -> 20 m (producto de 10 m);
     - 10 m -> 40 m -> 10 m (producto de 2,5 m).
2. Opcional: el par de referencia de SEN2SR (example_data.safetensor de
   SEN2SRLite/NonReference_RGBN_x4): 10 m y 2,5 m reales del mismo lugar.

Los índices (NDVI, NBR...) se comparan en los mismos dos casos contra dos
alternativas: ampliar el índice ya calculado con la resolución de entrada, y
calcularlo con las bandas ampliadas (a 10 m, con las de 10 m intactas).

Las imágenes degradadas se escriben con píxel nominal de 10 y 20 m, que es lo
que la red espera. Uso, con florast, rasterio, numpy y safetensors:
    python compare_sr.py carpeta_de_trabajo [example_data.safetensor]
Necesita red la primera vez (lee ~10 km de una escena).
"""

import os
import sys

import numpy as np
import rasterio
from rasterio.transform import from_origin

import florast

TEN = ["B02", "B03", "B04", "B08"]
TWENTY = ["B05", "B06", "B07", "B8A", "B11", "B12"]
# (nombre, bbox ~10 x 10 km, fechas)
SITES = [
    ("agrícola (O'Higgins)", (-71.10, -34.45, -70.99, -34.36), "2026-01-01T00:00:00Z/2026-02-28T23:59:59Z"),
    ("urbano (Santiago)", (-70.72, -33.50, -70.61, -33.41), "2026-01-01T00:00:00Z/2026-02-28T23:59:59Z"),
]
FINE = ["ndvi", "gndvi", "savi", "evi", "ndwi"]  # solo bandas de 10 m
SWIR = ["nbr", "ndmi", "ndre", "mndwi", "ndbi"]  # alguna de 20 m
engine = florast.Engine(memory_mib=512, threads=6)


def write(path, a, px):
    with rasterio.open(path, "w", driver="GTiff", width=a.shape[1], height=a.shape[0], count=1,
                       dtype="float32", crs="EPSG:32719", transform=from_origin(3e5, 62e5, px, px),
                       tiled=True, blockxsize=256, blockysize=256) as d:
        d.write(a.astype("float32"), 1)


def down(a, f):
    h, w = a.shape[0] // f * f, a.shape[1] // f * f
    return a[:h, :w].reshape(h // f, f, w // f, f).mean((1, 3))


def cubic(a, f):
    """Interpolación cúbica (Catmull-Rom, centros de píxel, borde repetido)."""

    def axis(a):
        n = a.shape[0]
        x = (np.arange(n * f) + 0.5) / f - 0.5
        k = np.floor(x).astype(int)
        t = (x - k)[:, None]
        w = [((2 - t) * t - 1) * t / 2, ((3 * t - 5) * t * t + 2) / 2,
             ((4 - 3 * t) * t + 1) * t / 2, (t - 1) * t * t / 2]
        return sum(wi * a[np.clip(k + i - 1, 0, n - 1)] for i, wi in enumerate(w))

    out = axis(axis(a.astype("float64")).T).T
    # Control: una línea base mal alineada haría ver mejor a la red.
    assert np.corrcoef(down(out, f).ravel(), a.ravel())[0, 1] > 0.98
    return out


def show(title, names, truth, sr, base):
    print(f"\n{title}\n  banda   RMSE cúbica   RMSE red   cambio   detalle cúbica   detalle red")
    ratios = []
    for n, t, s, b in zip(names, truth, sr, base):
        k = (slice(16, -16),) * 2
        t, s, b = t[k], s[k], b[k]
        e = lambda x: float(np.sqrt(np.mean((x - t) ** 2)))  # noqa: E731
        # Correlación del detalle: la imagen menos su promedio de 4 x 4.
        hp = lambda x: (down(x, 1)[: x.shape[0] // 4 * 4, : x.shape[1] // 4 * 4]  # noqa: E731
                        - np.kron(down(x, 4), np.ones((4, 4)))).ravel()
        cc = lambda x: float(np.corrcoef(hp(x), hp(t))[0, 1])  # noqa: E731
        ratios.append(e(s) / e(b))
        print(f"  {n:4}  {e(b):10.5f}  {e(s):10.5f}  {100 * (ratios[-1] - 1):+6.1f} %"
              f"  {cc(b):12.3f}  {cc(s):12.3f}")
    print(f"  media: {100 * (np.mean(ratios) - 1):+.1f} % de error respecto de la cúbica")


def index(name, b):
    """Índice calculado con NumPy; `b`: banda -> reflectancia."""
    v = {k: np.maximum(a, 0) for k, a in b.items()}
    nir, red, green = v["B08"], v["B04"], v["B03"]
    if name == "evi":
        # No está acotado: unos pocos píxeles con denominador casi 0 decidirían
        # el error. Se limita igual en todas las alternativas.
        return np.clip(2.5 * (nir - red) / (nir + 6 * red - 7.5 * v["B02"] + 1), -1, 1)
    if name == "savi":
        return 1.5 * (nir - red) / (nir + red + 0.5)
    p, q = {"ndvi": ("B08", "B04"), "gndvi": ("B08", "B03"), "ndwi": ("B03", "B08"),
            "nbr": ("B08", "B12"), "ndmi": ("B08", "B11"), "ndre": ("B08", "B05"),
            "mndwi": ("B03", "B11"), "ndbi": ("B11", "B08")}[name]
    return (v[p] - v[q]) / (v[p] + v[q])


def show_indices(title, names, sr, truth, low, up, f):
    """`truth`, `low` y `up`: bandas reales, de entrada y ampliadas."""
    print(f"\n{title}\n  índice   RMSE índice ampliado   RMSE bandas ampliadas   RMSE red"
          "   cambio frente a cada una")
    for n, s in zip(names, sr):
        t = index(n, truth)
        s = np.clip(s, -1, 1) if n == "evi" else s
        k = (slice(16, -16),) * 2
        ok = np.isfinite(t) & np.isfinite(s)
        e = lambda x: float(np.sqrt(np.mean(((x - t) ** 2)[k][ok[k]])))  # noqa: E731
        a, b, c = e(cubic(index(n, low), f)), e(index(n, up)), e(s)
        print(f"  {n:6}  {a:12.5f}  {b:12.5f}  {c:12.5f}"
              f"  {100 * (c / a - 1):+6.1f} %  {100 * (c / b - 1):+6.1f} %")


def solve(work, res, bands, index=None):
    files = {}
    for n, a in bands.items():
        files[n] = os.path.join(work, f"in_{n}.tif")
        write(files[n], a, 10 if n in TEN else 20)
    out = os.path.join(work, "out.tif")
    florast.super_resolve(out, resolution=res, index=index, bands=files, engine=engine).result()
    with rasterio.open(out) as d:
        return d.read()


def site(work, name, bbox, when):
    # Las diez bandas reales, traídas con FloRast (las de 10 m van intactas).
    real = os.path.join(work, f"real_{name.split()[0]}.tif")
    if not os.path.exists(real):
        job = florast.super_resolve(real, resolution=10, bbox=bbox, datetime=when, engine=engine)
        print(name, job.result()["elapsed"], "s", job.report(), job.warnings())
    order = ["B02", "B03", "B04", "B05", "B06", "B07", "B08", "B8A", "B11", "B12"]
    with rasterio.open(real) as d:
        refl = {n: d.read(i + 1) * d.scales[i] + d.offsets[i] for i, n in enumerate(order)}
    side = min(refl["B02"].shape) // 16 * 16
    refl = {n: a[:side, :side].astype("float64") for n, a in refl.items()}
    # El promedio de 2 x 2 del producto de 10 m es la banda original de 20 m.
    native = {n: refl[n] if n in TEN else down(refl[n], 2) for n in order}

    low = {n: down(native[n], 4 if n in TEN else 2) for n in order}
    guide = {n: down(native[n], 2) for n in TEN}
    sr = solve(work, 10, guide | {n: low[n] for n in TWENTY})
    idx = [order.index(n) for n in TWENTY]
    show(f"{name}: bandas de 20 m reconstruidas desde 40 m (x2)", TWENTY,
         [native[n] for n in TWENTY], sr[idx], [cubic(low[n], 2) for n in TWENTY])

    up = guide | {n: cubic(low[n], 2) for n in TWENTY}
    show_indices(f"{name}: índices a 20 m desde 40 m (x2)", SWIR,
                 solve(work, 10, guide | {n: low[n] for n in TWENTY}, SWIR),
                 guide | {n: native[n] for n in TWENTY},
                 {n: down(a, 2) for n, a in guide.items()} | {n: low[n] for n in TWENTY}, up, 2)

    sr = solve(work, 2.5, {n: low[n] for n in TEN})
    rgbn = ["B04", "B03", "B02", "B08"]
    show(f"{name}: bandas de 10 m reconstruidas desde 40 m (x4)", rgbn,
         [native[n] for n in rgbn], sr, [cubic(low[n], 4) for n in rgbn])
    ten = {n: low[n] for n in TEN}
    show_indices(f"{name}: índices a 10 m desde 40 m (x4)", FINE, solve(work, 2.5, ten, FINE),
                 native, ten, {n: cubic(a, 4) for n, a in ten.items()}, 4)


def main():
    work = sys.argv[1]
    os.makedirs(work, exist_ok=True)
    if len(sys.argv) > 2:
        from safetensors.numpy import load_file

        d = load_file(sys.argv[2])
        lr, hr = d["lr"][0].astype("float64"), d["hr"][0].astype("float64")
        rgbn = ["B04", "B03", "B02", "B08"]
        sr = solve(work, 2.5, dict(zip(rgbn, lr)))
        show("Par de referencia de SEN2SR: 10 m -> 2,5 m contra 2,5 m real", rgbn, hr, sr,
             [cubic(a, 4) for a in lr])
        low = dict(zip(rgbn, lr))
        show_indices("Par de referencia: índices de 10 m a 2,5 m", FINE, solve(work, 2.5, low, FINE),
                     dict(zip(rgbn, hr)), low, {n: cubic(a, 4) for n, a in low.items()}, 4)
    for s in SITES:
        site(work, *s)


main()
