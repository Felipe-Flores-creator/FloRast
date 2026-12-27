# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""FloRast: motor ráster en Rust para imágenes satelitales a gran escala.

Todo el trabajo corre fuera del hilo que llama y con el GIL liberado:
las funciones que procesan devuelven de inmediato un :class:`Job` con
``progress()``, ``cancel()``, ``wait(timeout)`` y ``result()``.

Ejemplo (el caso emblemático)::

    import florast
    job = florast.composite(
        bbox=(-72.04, -34.52, -71.96, -34.46),
        datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
        output="ndvi_mediana.tif",
    )
    while not job.wait(0.5):
        print(job.progress())
    print(job.result())

Recortar con un polígono (GeoJSON) en vez de un rectángulo::

    job = florast.composite(aoi="predio.geojson", datetime=..., output=...)

Estadísticas zonales por polígono (sin GDAL, con memoria acotada)::

    job = florast.zonal_stats("ndvi_mediana.tif", "predios.geojson", "stats.csv")
    job.result()
    filas = florast.read_zonal_csv("stats.csv")

Mosaico de varios rásters, sin cargarlos en memoria::

    job = florast.mosaic(["a.tif", "b.tif"], "mosaico.tif")

Nubes de puntos LAS/LAZ a modelo de superficie o de terreno::

    job = florast.lidar_to_raster(["nube.laz"], "dsm.tif", resolution=1.0)
    job = florast.lidar_to_raster(["nube.laz"], "dtm.tif", resolution=1.0,
                                  statistic="mean", classes=[2])

Superresolución de Sentinel-2 con aprendizaje automático (a 10, 5 o 2,5 m)::

    job = florast.super_resolve("campo_2m5.tif", bbox=(-71.17, -34.34, -71.15, -34.32),
                                datetime="2026-01-01T00:00:00Z/2026-02-28T23:59:59Z")

Elija ``resolution=10``, ``5`` o ``2.5``. Con ``index``, la salida es el índice
en alta resolución (5 m por defecto): ``index="ndvi"`` o ``index=["nbr", "ndmi"]``

Etiquetar a mano en un panel del navegador, con polígonos o con cajas::

    r = florast.label_segmentation("orto.tif", "copas.geojson", ["pino", "maleza"]).result()
    r = florast.label_detection("orto.tif", "pinos.geojson", ["pino"]).result()

Entrenar un modelo con sus imágenes y polígonos GeoJSON, y luego usarlo::

    t = florast.train_segmenter([("orto.tif", "copas.geojson")], "copas.safetensors")
    print(t.result()["test"])     # métricas en zonas que la red no vio

Segmentación con un modelo propio (U-Net entrenada con FloRast o con PyTorch)::

    print(florast.model_info("copas.safetensors"))
    job = florast.segment("orto.tif", "copas.safetensors", "copas_clases.tif")

O clasificar píxel a píxel con Random Forest (o ``model="svm"``), con unas pocas muestras de cada clase::

    t = florast.train_classifier([("s2.tif", "muestras.geojson")], "suelo.safetensors",
                                 class_property="clase", indices=[(4, 3)])
    r = t.result()                # r["test"], r["importance"], r["warnings"]
    florast.segment("s2.tif", "suelo.safetensors", "suelo.tif").result()

Detección de árboles con los pesos de DeepForest, sin PyTorch::

    det = florast.detect_trees("orto.tif", "deepforest.safetensors", "arboles.geojson")
    cajas = det.result()          # lista de dicts: x0, y0, x1, y1, score, class

Entrenar un detector propio partiendo de DeepForest, y usarlo::

    t = florast.train_detector([("orto.tif", "pinos.geojson")], "pinos.safetensors",
                               "deepforest.safetensors")
    r = t.result()                # r["test_before"] y r["test"]: antes y después
    florast.detect_objects("otra.tif", "pinos.safetensors", "pinos_otra.geojson").result()

Autor: Felipe Flores Cuadra (fundador y desarrollador). Licencia MIT, la
misma de GDAL: uso libre, también comercial, conservando el aviso de autoría
(ver ``LICENSE``). Contacto: felipe.ignacio.geo@gmail.com
"""

__author__ = "Felipe Flores Cuadra"
__license__ = "MIT"

from ._florast import (
    CancelledError,
    CorruptFileError,
    DetectJob,
    Engine,
    FileError,
    FloRastError,
    InternalError,
    InvalidInputError,
    Job,
    NetworkError,
    NotFoundError,
    OutOfMemoryError,
    TrainJob,
    UnsupportedError,
    composite,
    detect_trees,
    lidar_to_raster,
    model_info,
    mosaic,
    segment,
    super_resolve,
    train_classifier,
    train_detector,
    train_segmenter,
    version,
    zonal_stats,
)

from .label import LabelSession, label_detection, label_segmentation

__version__ = version()

#: La misma función que :func:`detect_trees`, para detectores propios
#: (entrenados con :func:`train_detector`).
detect_objects = detect_trees


def read_zonal_csv(path):
    """Lee el CSV de :func:`zonal_stats` como una lista de dicts. Los campos
    ``_count`` (int) y ``_sum``, ``_mean``, ``_min``, ``_max``, ``_stdev``
    (float, o ``None`` si el polígono no tiene píxeles válidos) se
    convierten; los atributos quedan como texto."""
    import csv

    out = []
    with open(path, newline="", encoding="utf-8") as f:
        for row in csv.DictReader(f):
            for k in ("_sum", "_mean", "_min", "_max", "_stdev"):
                row[k] = float(row[k]) if row.get(k) else None
            row["_count"] = int(row["_count"])
            out.append(row)
    return out

#: Clases SCL de Sentinel-2 excluidas por defecto: sin dato, saturado,
#: sombra de nube, nube media y alta probabilidad, cirros.
DEFAULT_SCL_EXCLUDE = (0, 1, 3, 8, 9, 10)

__all__ = [
    "CancelledError",
    "CorruptFileError",
    "DEFAULT_SCL_EXCLUDE",
    "DetectJob",
    "Engine",
    "FileError",
    "FloRastError",
    "InternalError",
    "InvalidInputError",
    "Job",
    "LabelSession",
    "NetworkError",
    "NotFoundError",
    "OutOfMemoryError",
    "TrainJob",
    "UnsupportedError",
    "composite",
    "detect_objects",
    "detect_trees",
    "label_detection",
    "label_segmentation",
    "lidar_to_raster",
    "model_info",
    "mosaic",
    "read_zonal_csv",
    "segment",
    "super_resolve",
    "train_classifier",
    "train_detector",
    "train_segmenter",
    "version",
    "zonal_stats",
]
