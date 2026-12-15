# FloRast, complemento de QGIS. Copyright (C) 2026 Felipe Flores.
# SPDX-License-Identifier: GPL-2.0-or-later
"""Algoritmos de Processing de FloRast.

Reglas (ver ``docs/DESIGN.md`` §5.6):

- ``processAlgorithm`` corre en el hilo de Processing (sin ``NoThreading``):
  lanza el trabajo y espera en pasos cortos (``wait(0.1)``), revisando
  ``feedback.isCanceled()`` y publicando el progreso. Nunca toca la interfaz.
- El trabajo pesado corre en el motor de Rust, con el GIL liberado, o en un
  proceso trabajador (modo aislado, por defecto): si ese proceso muere, el
  algoritmo falla con un mensaje claro y QGIS sigue funcionando.
- La capa de salida la carga Processing en el hilo principal.
"""

import os
import tempfile

from qgis.core import (
    QgsCoordinateReferenceSystem,
    QgsCoordinateTransform,
    QgsFeature,
    QgsFeatureSink,
    QgsField,
    QgsFields,
    QgsProcessing,
    QgsProcessingAlgorithm,
    QgsProcessingException,
    QgsProcessingParameterBand,
    QgsProcessingParameterBoolean,
    QgsProcessingParameterEnum,
    QgsProcessingParameterExtent,
    QgsProcessingParameterFeatureSink,
    QgsProcessingParameterFeatureSource,
    QgsProcessingParameterNumber,
    QgsProcessingParameterRasterDestination,
    QgsProcessingParameterRasterLayer,
    QgsProcessingParameterString,
)

from .engine import load_florast

INDICES = ["ndvi", "ndwi", "nbr", "evi"]
INDEX_NAMES = [
    "NDVI (vegetación)",
    "NDWI (agua, McFeeters)",
    "NBR (área quemada)",
    "EVI (vegetación, corrige suelo y atmósfera)",
]
STATS = ["median", "mean", "min", "max", "count"]
STAT_NAMES = ["Mediana", "Media", "Mínimo", "Máximo", "Conteo de observaciones válidas"]

#: Clases SCL de Sentinel-2 excluidas con la máscara de nubes.
SCL_EXCLUDE = [0, 1, 3, 8, 9, 10]


def _number_type(kind):
    """Tipo de un parámetro numérico ("Double" o "Integer") en QGIS 3 y 4."""
    try:
        from qgis.core import Qgis

        return getattr(Qgis.ProcessingNumberParameterType, kind)
    except AttributeError:  # QGIS < 3.36
        return getattr(QgsProcessingParameterNumber, kind)


def _field_type(kind):
    """Tipo de campo ("Int" o "Double") en QGIS 3 y 4."""
    try:
        from qgis.PyQt.QtCore import QMetaType

        return {"Int": QMetaType.Type.LongLong, "Double": QMetaType.Type.Double}[kind]
    except (ImportError, AttributeError):
        from qgis.PyQt.QtCore import QVariant

        return {"Int": QVariant.LongLong, "Double": QVariant.Double}[kind]


def write_geojson(source, path, feedback=None):
    """Escribe los polígonos de ``source`` en un GeoJSON que FloRast lee sin
    GDAL. Usa el CRS de la capa si tiene código EPSG (sin reproyectar); si
    no, los lleva a EPSG:4326. Devuelve la lista de ids de los elementos, en
    el orden del archivo (el ``fid`` del CSV de FloRast es su posición)."""
    crs = source.sourceCrs()
    authid = crs.authid() if crs.isValid() else ""
    transform = None
    if not authid.upper().startswith("EPSG:"):
        from qgis.core import QgsProject

        wgs84 = QgsCoordinateReferenceSystem("EPSG:4326")
        transform = QgsCoordinateTransform(crs, wgs84, QgsProject.instance())
        authid = "EPSG:4326"
    ids = []
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write('{"type":"FeatureCollection","crs":{"type":"name","properties":{"name":"%s"}},"features":[' % authid)
        first = True
        for feat in source.getFeatures():
            if feedback is not None and feedback.isCanceled():
                break
            g = feat.geometry()
            if g is not None and not g.isNull() and transform is not None:
                g = type(g)(g)
                g.transform(transform)
            geom = "null" if g is None or g.isNull() else g.asJson(17)
            f.write(("" if first else ",") + '{"type":"Feature","properties":{},"geometry":%s}' % geom)
            first = False
            ids.append(feat.id())
        f.write("]}")
    return ids


def wait_job(job, feedback, florast):
    """Espera un trabajo de FloRast en pasos cortos, con cancelación y
    progreso. Devuelve el dict del resultado, o ``None`` si se canceló."""
    stage = None
    cancelled = False
    while not job.wait(0.1):
        if feedback.isCanceled() and not cancelled:
            job.cancel()
            cancelled = True
        p = job.progress()
        if p["stage"] != stage:
            stage = p["stage"]
            feedback.setProgressText(stage)
        if p["blocks_total"]:
            feedback.setProgress(100.0 * p["fraction"])
    for w in job.warnings():
        feedback.pushWarning(w)
    try:
        return job.result()
    except florast.CancelledError:
        feedback.pushInfo("Cancelado: no se escribió ninguna salida.")
        return None
    except florast.FloRastError as e:
        raise QgsProcessingException(str(e)) from None


def _advanced(p):
    try:
        from qgis.core import Qgis

        p.setFlags(p.flags() | Qgis.ProcessingParameterFlag.Advanced)
    except AttributeError:  # QGIS < 3.36
        p.setFlags(p.flags() | QgsProcessingParameterBoolean.FlagAdvanced)
    return p


class CompositeAlgorithm(QgsProcessingAlgorithm):
    EXTENT = "EXTENT"
    AOI = "AOI"
    START = "START"
    END = "END"
    INDEX = "INDEX"
    STATISTIC = "STATISTIC"
    MASK_CLOUDS = "MASK_CLOUDS"
    MAX_CLOUD = "MAX_CLOUD"
    RESOLUTION = "RESOLUTION"
    MEMORY_MIB = "MEMORY_MIB"
    ISOLATED = "ISOLATED"
    SKIP_FAILED = "SKIP_FAILED"
    CATALOG = "CATALOG"
    OUTPUT = "OUTPUT"

    def createInstance(self):  # noqa: N802
        return CompositeAlgorithm()

    def name(self):
        return "composite"

    def displayName(self):  # noqa: N802
        return "Composición temporal de índice espectral (Sentinel-2)"

    def group(self):
        return "Imágenes satelitales"

    def groupId(self):  # noqa: N802
        return "satellite"

    def shortHelpString(self):  # noqa: N802
        return (
            "Busca escenas Sentinel-2 L2A en un catálogo STAC (por defecto Earth "
            "Search), calcula el índice elegido por fecha con la máscara de nubes "
            "SCL y lo resume en el tiempo (p. ej. mediana del verano). Reproyecta "
            "a UTM y une escenas de varias zonas UTM.\n\n"
            "El cálculo corre en un motor en Rust con un presupuesto de memoria "
            "fijo; se puede cancelar en cualquier momento. En modo aislado (por "
            "defecto) corre en un proceso separado: si el motor fallara, QGIS no "
            "se cierra.\n\n"
            "Región: un rectángulo o, si se elige una capa de polígonos, el "
            "polígono (todo lo que queda fuera sale sin dato).\n\n"
            "Salida: GeoTIFF optimizado para la nube (COG), Float32."
        )

    def initAlgorithm(self, config=None):  # noqa: N802
        self.addParameter(
            QgsProcessingParameterExtent(self.EXTENT, "Región (rectángulo)", optional=True)
        )
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.AOI,
                "Región (polígonos; recorta la salida)",
                [QgsProcessing.TypeVectorPolygon],
                optional=True,
            )
        )
        self.addParameter(
            QgsProcessingParameterString(self.START, "Fecha inicial (AAAA-MM-DD)", "2025-12-01")
        )
        self.addParameter(
            QgsProcessingParameterString(self.END, "Fecha final (AAAA-MM-DD)", "2026-02-28")
        )
        self.addParameter(
            QgsProcessingParameterEnum(self.INDEX, "Índice", options=INDEX_NAMES, defaultValue=0)
        )
        self.addParameter(
            QgsProcessingParameterEnum(
                self.STATISTIC, "Estadístico temporal", options=STAT_NAMES, defaultValue=0
            )
        )
        self.addParameter(
            QgsProcessingParameterBoolean(
                self.MASK_CLOUDS, "Enmascarar nubes, sombras y sin dato (SCL)", True
            )
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.MAX_CLOUD,
                "Nubosidad máxima de la escena (%)",
                _number_type("Double"),
                100.0,
                minValue=0.0,
                maxValue=100.0,
            )
        )
        self.addParameter(
            QgsProcessingParameterNumber(
                self.RESOLUTION,
                "Resolución (m)",
                _number_type("Double"),
                10.0,
                minValue=1.0,
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterNumber(
                    self.MEMORY_MIB,
                    "Memoria máxima del motor (MiB; 0 = automática)",
                    _number_type("Integer"),
                    0,
                    minValue=0,
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean(
                    self.ISOLATED,
                    "Ejecutar en un proceso separado (recomendado: QGIS sigue funcionando aunque el motor falle)",
                    True,
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean(
                    self.SKIP_FAILED,
                    "Omitir escenas que no se puedan leer (se informan en el registro)",
                    True,
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterString(
                    self.CATALOG,
                    "Catálogo STAC",
                    "https://earth-search.aws.element84.com/v1",
                )
            )
        )
        self.addParameter(
            QgsProcessingParameterRasterDestination(self.OUTPUT, "Composición")
        )

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        florast, error = load_florast()
        if florast is None:
            raise QgsProcessingException(error)
        wgs84 = QgsCoordinateReferenceSystem("EPSG:4326")
        aoi_source = self.parameterAsSource(parameters, self.AOI, context)
        aoi = None
        bbox = None
        if aoi_source is not None:
            tmp = tempfile.mkdtemp(prefix="florast-")
            aoi = os.path.join(tmp, "region.geojson")
            write_geojson(aoi_source, aoi, feedback)
        else:
            ext = self.parameterAsExtent(parameters, self.EXTENT, context, wgs84)
            if ext.isEmpty():
                raise QgsProcessingException("Elija una región: un rectángulo o una capa de polígonos.")
            bbox = (ext.xMinimum(), ext.yMinimum(), ext.xMaximum(), ext.yMaximum())
        start = self.parameterAsString(parameters, self.START, context).strip()
        end = self.parameterAsString(parameters, self.END, context).strip()
        datetime = f"{start}T00:00:00Z/{end}T23:59:59Z"
        max_cloud = self.parameterAsDouble(parameters, self.MAX_CLOUD, context)
        memory = self.parameterAsInt(parameters, self.MEMORY_MIB, context)
        isolated = self.parameterAsBoolean(parameters, self.ISOLATED, context)
        output = self.parameterAsOutputLayer(parameters, self.OUTPUT, context)
        if not output.lower().endswith((".tif", ".tiff")):
            output += ".tif"
        os.makedirs(os.path.dirname(os.path.abspath(output)), exist_ok=True)
        params = dict(
            index=INDICES[self.parameterAsEnum(parameters, self.INDEX, context)],
            statistic=STATS[self.parameterAsEnum(parameters, self.STATISTIC, context)],
            scl_exclude=SCL_EXCLUDE
            if self.parameterAsBoolean(parameters, self.MASK_CLOUDS, context)
            else [],
            max_cloud=max_cloud if max_cloud < 100.0 else None,
            resolution=self.parameterAsDouble(parameters, self.RESOLUTION, context),
            skip_failed=self.parameterAsBoolean(parameters, self.SKIP_FAILED, context),
            catalog=self.parameterAsString(parameters, self.CATALOG, context).strip() or None,
        )
        region = (
            "polígono" if aoi else f"rectángulo (lon/lat) {', '.join(f'{v:.5f}' for v in bbox)}"
        )
        feedback.pushInfo(
            f"Región: {region}; fechas {start} → {end}; "
            f"modo {'aislado (proceso separado)' if isolated else 'en proceso'}"
        )
        try:
            if isolated:
                from florast import isolated as iso

                job = iso.composite(
                    bbox, datetime, output, aoi=aoi, memory_mib=memory or None, **params
                )
            else:
                engine = florast.Engine(memory_mib=memory) if memory else None
                job = florast.composite(bbox, datetime, output, aoi=aoi, engine=engine, **params)
        except florast.FloRastError as e:
            raise QgsProcessingException(str(e)) from None

        r = wait_job(job, feedback, florast)
        if r is None:
            return {}
        feedback.setProgress(100.0)
        feedback.pushInfo(f"Listo en {r['elapsed']:.1f} s: {r['path']}")
        if isolated and r.get("memory_peak") is not None:
            feedback.pushInfo(
                f"Memoria del motor: pico {r['memory_peak'] / 2**20:.0f} MiB de "
                f"{r['memory_limit'] / 2**20:.0f} MiB"
            )
        return {self.OUTPUT: r["path"]}


STAT_FIELDS = ["_count", "_sum", "_mean", "_min", "_max", "_stdev"]


class ZonalStatsAlgorithm(QgsProcessingAlgorithm):
    INPUT = "INPUT"
    BAND = "BAND"
    ZONES = "ZONES"
    PREFIX = "PREFIX"
    MEMORY_MIB = "MEMORY_MIB"
    ISOLATED = "ISOLATED"
    OUTPUT = "OUTPUT"

    def createInstance(self):  # noqa: N802
        return ZonalStatsAlgorithm()

    def name(self):
        return "zonalstats"

    def displayName(self):  # noqa: N802
        return "Estadísticas zonales (memoria acotada)"

    def group(self):
        return "Ráster y vector"

    def groupId(self):  # noqa: N802
        return "rastervector"

    def shortHelpString(self):  # noqa: N802
        return (
            "Para cada polígono, resume los píxeles de una banda cuyo centro cae "
            "dentro: conteo, suma, media, mínimo, máximo y desviación estándar "
            "(sin dato excluido). Misma regla que GDAL (gdal_rasterize).\n\n"
            "El ráster se recorre una sola vez, por bloques y dentro de un límite "
            "de memoria fijo, y solo la parte que cubren los polígonos. El ráster "
            "puede ser un GeoTIFF/COG local o una URL http(s). Se puede cancelar "
            "en cualquier momento.\n\n"
            "Salida: una copia de la capa de polígonos con los campos de "
            "estadísticas agregados."
        )

    def initAlgorithm(self, config=None):  # noqa: N802
        self.addParameter(QgsProcessingParameterRasterLayer(self.INPUT, "Ráster (GeoTIFF/COG)"))
        self.addParameter(QgsProcessingParameterBand(self.BAND, "Banda", 1, self.INPUT))
        self.addParameter(
            QgsProcessingParameterFeatureSource(
                self.ZONES, "Polígonos", [QgsProcessing.TypeVectorPolygon]
            )
        )
        self.addParameter(
            QgsProcessingParameterString(self.PREFIX, "Prefijo de los campos", "_")
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterNumber(
                    self.MEMORY_MIB,
                    "Memoria máxima del motor (MiB; 0 = automática)",
                    _number_type("Integer"),
                    0,
                    minValue=0,
                )
            )
        )
        self.addParameter(
            _advanced(
                QgsProcessingParameterBoolean(
                    self.ISOLATED,
                    "Ejecutar en un proceso separado (recomendado: QGIS sigue funcionando aunque el motor falle)",
                    True,
                )
            )
        )
        self.addParameter(
            QgsProcessingParameterFeatureSink(
                self.OUTPUT, "Estadísticas zonales", QgsProcessing.TypeVectorPolygon
            )
        )

    def processAlgorithm(self, parameters, context, feedback):  # noqa: N802
        florast, error = load_florast()
        if florast is None:
            raise QgsProcessingException(error)
        layer = self.parameterAsRasterLayer(parameters, self.INPUT, context)
        if layer is None:
            raise QgsProcessingException("Elija un ráster.")
        raster = layer.source().split("|")[0]
        if raster.startswith("/vsicurl/"):
            raster = raster[len("/vsicurl/"):]
        band = self.parameterAsInt(parameters, self.BAND, context) or 1
        zones = self.parameterAsSource(parameters, self.ZONES, context)
        if zones is None:
            raise QgsProcessingException("Elija una capa de polígonos.")
        prefix = self.parameterAsString(parameters, self.PREFIX, context)
        memory = self.parameterAsInt(parameters, self.MEMORY_MIB, context)
        isolated = self.parameterAsBoolean(parameters, self.ISOLATED, context)

        tmp = tempfile.mkdtemp(prefix="florast-")
        geojson = os.path.join(tmp, "zonas.geojson")
        csv_path = os.path.join(tmp, "estadisticas.csv")
        ids = write_geojson(zones, geojson, feedback)
        if feedback.isCanceled():
            return {}
        feedback.pushInfo(
            f"{len(ids)} polígono(s); ráster {raster}, banda {band}; "
            f"modo {'aislado (proceso separado)' if isolated else 'en proceso'}"
        )
        try:
            if isolated:
                from florast import isolated as iso

                job = iso.zonal_stats(raster, geojson, csv_path, band=band, memory_mib=memory or None)
            else:
                engine = florast.Engine(memory_mib=memory) if memory else None
                job = florast.zonal_stats(raster, geojson, csv_path, band=band, engine=engine)
        except florast.FloRastError as e:
            raise QgsProcessingException(str(e)) from None
        r = wait_job(job, feedback, florast)
        if r is None:
            return {}
        rows = florast.read_zonal_csv(csv_path)
        stats = {ids[int(row["fid"])]: row for row in rows}

        fields = QgsFields(zones.fields())
        names = [prefix + k[1:] for k in STAT_FIELDS]
        for name, k in zip(names, STAT_FIELDS):
            fields.append(QgsField(name, _field_type("Int" if k == "_count" else "Double")))
        sink, dest = self.parameterAsSink(
            parameters, self.OUTPUT, context, fields, zones.wkbType(), zones.sourceCrs()
        )
        if sink is None:
            raise QgsProcessingException("No se pudo crear la capa de salida.")
        for feat in zones.getFeatures():
            if feedback.isCanceled():
                return {}
            row = stats.get(feat.id(), {})
            out = QgsFeature(fields)
            out.setGeometry(feat.geometry())
            out.setAttributes(list(feat.attributes()) + [row.get(k) for k in STAT_FIELDS])
            sink.addFeature(out, QgsFeatureSink.FastInsert)
        feedback.setProgress(100.0)
        feedback.pushInfo(f"Listo en {r['elapsed']:.1f} s.")
        if isolated and r.get("memory_peak") is not None:
            feedback.pushInfo(
                f"Memoria del motor: pico {r['memory_peak'] / 2**20:.0f} MiB de "
                f"{r['memory_limit'] / 2**20:.0f} MiB"
            )
        return {self.OUTPUT: dest}
