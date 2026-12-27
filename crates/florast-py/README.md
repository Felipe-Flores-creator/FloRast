# FloRast

**Español** | [English](#english)

Motor ráster en Rust para imágenes satelitales a gran escala, que se usa desde Python y QGIS
**sin congelar ni cerrar la aplicación**.

FloRast busca escenas Sentinel-2 en un catálogo STAC, las lee por partes desde la nube (COG),
las reproyecta a una grilla común (aunque crucen zonas UTM), calcula un índice espectral con
máscara de nubes y lo resume en el tiempo (mediana, media, percentiles…). Todo por bloques,
dentro de un límite de memoria fijo y con cancelación en milisegundos. No necesita GDAL.

También hace **estadísticas zonales, mosaicos de ortofotos de dron, LiDAR (LAS/LAZ) a DSM y DTM,
superresolución de Sentinel-2 y GeoIA**: detección de árboles, segmentación y entrenamiento de modelos propios.

Estado: **0.0.7, en desarrollo (alfa)**. Wheel para **Windows de 64 bits**, Python ≥ 3.10.

## Instalación

```
pip install florast
```

## Proyecto abierto y en continua actualización

- **Vea las pruebas:** [FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas) es un repositorio público con datos reales, imágenes de los
  resultados, el código para repetirlos y sus límites.
- **Colabore:** haga un *fork*, cree una rama y abra un *pull request*. Cómo hacerlo:
  [CONTRIBUTING.md](https://github.com/Felipe-Flores-creator/FloRast/blob/main/CONTRIBUTING.md). Errores e ideas: [issues](https://github.com/Felipe-Flores-creator/FloRast/issues).
- **Siga los cambios:** FloRast está en desarrollo activo; lo nuevo de cada versión está en
  [versiones](https://github.com/Felipe-Flores-creator/FloRast/releases).

## Para qué sirve

| Necesita | Use |
|---|---|
| NDVI, NDWI, NBR o EVI de Sentinel-2 sin nubes, para una zona y unas fechas | `florast.composite` |
| Estadísticas de un ráster por polígono (predios, potreros, cuencas) | `florast.zonal_stats` |
| Unir ortofotos de dron o modelos de elevación | `florast.mosaic` |
| Pasar LiDAR (LAS/LAZ) a DSM o DTM | `florast.lidar_to_raster` |
| Mejorar Sentinel-2 a 10, 5 o 2,5 m | `florast.super_resolve` |
| Detectar o contar árboles en fotos aéreas | `florast.detect_trees` |
| Clasificar píxeles con un modelo propio (copas, área quemada, cultivos) | `florast.train_segmenter` y `florast.segment` |
| Clasificar coberturas con unas pocas muestras de cada clase (Random Forest o SVM) | `florast.train_classifier` y `florast.segment` |
| Dibujar etiquetas sobre una imagen, en el navegador | `florast.label_segmentation` y `florast.label_detection` |
| Detectar sus propios objetos en fotos aéreas | `florast.train_detector` y `florast.detect_objects` |

## Composición temporal de un índice

```python
import florast

job = florast.composite(
    bbox=(-72.04, -34.52, -71.96, -34.46),               # oeste, sur, este, norte (grados)
    datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
    output="ndvi_mediana.tif",
    index="ndvi",                                        # ndvi, ndwi, nbr, evi
    statistic="median",                                  # median, mean, min, max, count, p90…
    engine=florast.Engine(memory_mib=512),               # opcional: límite de memoria
)
while not job.wait(0.5):          # vuelve de inmediato; el trabajo corre en segundo plano
    print(job.progress())
print(job.result())               # job.cancel() lo detiene en cualquier momento
```

Para correr el motor en un proceso separado (si falla, el proceso que llama sigue vivo):
`florast.isolated.composite(...)`, con los mismos parámetros.

## Polígonos y estadísticas zonales

```python
# Composición recortada con un polígono (fuera de él, sin dato).
job = florast.composite(aoi="predio.geojson", datetime="2026-01-01T00:00:00Z/2026-01-31T23:59:59Z",
                        output="ndvi_predio.tif")

# Estadísticas por polígono: conteo, suma, media, mín., máx. y desviación estándar.
job = florast.zonal_stats("ndvi_mediana.tif", "potreros.geojson", "ndvi_por_potrero.csv", band=1)
job.result()
filas = florast.read_zonal_csv("ndvi_por_potrero.csv")
```

El ráster puede ser local o una URL `http(s)://` (GeoTIFF por teselas o por franjas, sin
compresión o con Deflate, LZW, ZSTD o JPEG, como los ortomosaicos de dron). Los polígonos van en GeoJSON (lon/lat o con
código EPSG).

## Mosaicos y LiDAR

```python
motor = florast.Engine(memory_mib=256)         # RAM que puede usar FloRast

# Une rásters, por ejemplo los tiles de un ortomosaico de dron.
florast.mosaic(["tile_1.tif", "tile_2.tif"], "ortomosaico.tif", engine=motor).result()

# Nube de puntos LAS/LAZ → modelo de superficie, o de terreno con los puntos de suelo.
florast.lidar_to_raster(["nube.laz"], "dsm.tif", resolution=1.0).result()
florast.lidar_to_raster(["nube.laz"], "dtm.tif", resolution=1.0, statistic="mean", classes=[2]).result()
```

## Superresolución de Sentinel-2 (aprendizaje automático)

Usted elige la resolución (10, 5 o 2,5 m) y la memoria; la red trabaja por bloques dentro del límite.

```python
region = dict(bbox=(-71.10, -34.45, -70.99, -34.36), datetime="2026-01-01T00:00:00Z/2026-02-28T23:59:59Z")
motor = florast.Engine(memory_mib=256)

florast.super_resolve("campo_10m.tif", resolution=10, engine=motor, **region).result()  # las diez bandas a 10 m
florast.super_resolve("campo_5m.tif", resolution=5, engine=motor, **region).result()    # las diez bandas a 5 m

# Índices en alta resolución, uno por banda (a 5 m si no indica resolution).
florast.super_resolve("fuego_5m.tif", index=["nbr", "ndmi"], engine=motor, **region).result()
florast.super_resolve("ndvi_5m.tif", index="ndvi", engine=motor, **region).result()
```

No necesita tarjeta gráfica ni instalar PyTorch. Las redes de 5 y 10 m se reentrenaron para FloRast con 36
escenas reales. Medido en zonas que no vieron, frente a la ampliación común (cúbica): bandas de 20 m a 10 m,
**60 a 62 % menos error**; NBR a 5 m, **21 a 36 % menos**; NDVI a 5 m, **9 a 22 % menos**. A 2,5 m (solo rojo,
verde, azul e infrarrojo) la ganancia es de 0 a 4 %. El detalle añadido es una estimación, no una medición: el
promedio de cada píxel original se conserva.

## GeoIA: etiquetar, entrenar, segmentar y detectar

Todo el flujo dentro de FloRast, en Rust y en CPU: **sin PyTorch, sin GDAL y sin tarjeta gráfica**.

```python
# 1. Etiquetar a mano en un panel del navegador: polígonos (label_segmentation) o cajas (label_detection).
florast.label_segmentation("orto.tif", "copas.geojson", ["copa"]).result()
#    O que FloRast proponga las copas, para corregirlas en ese panel (class_property="class") o en QGIS.
florast.detect_trees("orto.tif", "deepforest.safetensors", "copas.geojson", shape="ellipse").result()

# 2. Entrenar con sus imágenes y polígonos, y segmentar otra imagen.
florast.train_segmenter([("orto.tif", "copas.geojson")], "copas.safetensors").result()
florast.segment("otra_orto.tif", "copas.safetensors", "copas_clases.tif").result()

# 3. O ajustar el detector a sus objetos (pinos, palmas, plantas…) y usarlo.
florast.train_detector([("orto.tif", "pinos.geojson")], "pinos.safetensors",
                       "deepforest.safetensors").result()
florast.detect_objects("otra_orto.tif", "pinos.safetensors", "pinos.geojson").result()

# 4. O clasificar píxeles con Random Forest o SVM: bastan unas muestras de cada clase y se entrena en minutos o menos.
florast.train_classifier([("sentinel2.tif", "muestras.geojson")], "cobertura.safetensors",
                         class_property="clase").result()
florast.segment("sentinel2.tif", "cobertura.safetensors", "cobertura.tif").result()
```

![Área quemada en Penco y Concepción, Chile, segmentada con FloRast](https://raw.githubusercontent.com/Felipe-Flores-creator/FloRast_pruebas/main/resultados/area_quemada_penco/2_penco_lirquen.png)

*Incendio de Penco y Concepción (Chile, enero de 2026): red entrenada con FloRast en otro incendio y aplicada
aquí con Sentinel-2. IoU de 0,66 frente al mapa de Copernicus; un umbral de dNBR da 0,65.*

Ajustar el detector con 160 fotos subió los árboles encontrados de 26 % a 62 % en 60 fotos de vuelos que no vio, pero
8 de cada 10 cajas no calzaban con un árbol etiquetado (umbral por defecto): revíselas, o suba `score_thresh`.

Random Forest y SVM no ganan siempre: con datos reales, la SVM lineal superó a la red en copas de árboles (IoU de 0,50 frente
a 0,45), pero en el incendio los dos perdieron contra un umbral de dNBR (0,61 el mejor, frente a 0,65). Ver la
[prueba 10](https://github.com/Felipe-Flores-creator/FloRast_pruebas/tree/main/pruebas/10_modelos_clasicos).

Los pesos de DeepForest (licencia MIT, unos 130 MB) se bajan aparte: ver la
[guía de uso](https://github.com/Felipe-Flores-creator/FloRast/blob/main/docs/GUIA_DE_USO.md). Entrenar en CPU es
lento y con pocos datos la mejora puede ser chica. Pruebas con datos reales y sus límites:
[FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas).

## Memoria y velocidad

```python
motor = florast.Engine(profile="ahorro")       # 256 MB y 2 núcleos: deja el equipo libre, más lento
motor = florast.Engine(profile="equilibrado")  # por defecto: la mitad de la RAM disponible
motor = florast.Engine(profile="rapido")       # más memoria para la caché: menos descargas repetidas

# O con números exactos (mandan sobre el perfil):
motor = florast.Engine(memory_mib=1024, threads=4, cache_fraction=0.5)
```

## Repositorio público: se reciben aportes de código

El código de FloRast es público: <https://github.com/Felipe-Flores-creator/FloRast>. Cualquier persona puede proponer mejoras:

1. Haga un *fork* del repositorio y cree una **rama** con sus cambios.
2. Abra un *pull request* contra la rama `main`, diciendo qué cambia y por qué.

Para errores, ideas o preguntas, abra un [issue](https://github.com/Felipe-Flores-creator/FloRast/issues). Los detalles están en
[CONTRIBUTING.md](https://github.com/Felipe-Flores-creator/FloRast/blob/main/CONTRIBUTING.md). Las propuestas las revisa
Felipe Flores, y el historial conserva la autoría de cada aporte.

## Autor y soporte

FloRast es creado y mantenido por **Felipe Flores Cuadra**, fundador y desarrollador. Contacto
y aportes voluntarios: felipe.ignacio.geo@gmail.com

## Licencia

FloRast tiene licencia **[MIT](https://github.com/Felipe-Flores-creator/FloRast/blob/main/LICENSE)**, la misma de GDAL. Se puede usar, modificar, distribuir y
vender, también dentro de productos comerciales y cerrados.

**La condición es el reconocimiento:** toda copia de FloRast, o producto que lo incluya, debe conservar
el aviso *«Copyright (c) 2026 Felipe Flores Cuadra»* y el texto de la licencia. Para mencionarlo en
documentos, créditos o publicaciones:

> Este producto utiliza FloRast, desarrollado por Felipe Flores Cuadra.

Se entrega sin garantía. Los componentes de terceros mantienen sus licencias ([THIRD_PARTY.md](https://github.com/Felipe-Flores-creator/FloRast/blob/main/THIRD_PARTY.md)).

Las versiones 0.0.1 a 0.0.3 se publicaron con la licencia anterior; MIT rige desde la 0.0.4.

---

<a id="english"></a>

## English

A Rust raster engine for large-scale satellite imagery, usable from Python and QGIS **without
freezing or crashing the application**.

FloRast searches a STAC catalog for Sentinel-2 scenes, reads them piece by piece from the cloud
(COG), reprojects them to a common grid (even across UTM zones), computes a spectral index with a
cloud mask and summarises it over time (median, mean, percentiles…). Everything runs block by
block, within a fixed memory limit and with millisecond cancellation. No GDAL required.

It also does **zonal statistics, drone orthomosaic mosaicking, LiDAR (LAS/LAZ) to DSM and DTM, Sentinel-2
super-resolution and GeoAI**: tree detection, image segmentation and training of your own models.

Status: **0.0.7, under development (alpha)**. Wheel for **64-bit Windows**, Python ≥ 3.10.

```
pip install florast
```

### Open project, continuously updated

- **See the tests:** [FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas) is a public repository with real data, images of the results,
  the code to repeat them and their limits (in Spanish).
- **Contribute:** fork the repository, create a branch and open a pull request. How to:
  [CONTRIBUTING.en.md](https://github.com/Felipe-Flores-creator/FloRast/blob/main/CONTRIBUTING.en.md). Bugs and ideas: [issues](https://github.com/Felipe-Flores-creator/FloRast/issues).
- **Follow the changes:** FloRast is in active development; what is new in each version is listed under
  [releases](https://github.com/Felipe-Flores-creator/FloRast/releases).

### What it is for

| You need | Use |
|---|---|
| Cloud-free Sentinel-2 NDVI, NDWI, NBR or EVI for an area and dates | `florast.composite` |
| Raster statistics per polygon (farms, paddocks, watersheds) | `florast.zonal_stats` |
| To merge drone orthophotos or elevation models | `florast.mosaic` |
| LiDAR (LAS/LAZ) to DSM or DTM | `florast.lidar_to_raster` |
| Sentinel-2 enhanced to 10, 5 or 2.5 m | `florast.super_resolve` |
| To detect or count trees in aerial photos | `florast.detect_trees` |
| To classify pixels with your own model (crowns, burned area, crops) | `florast.train_segmenter` and `florast.segment` |
| To classify land cover from a few samples of each class (Random Forest or SVM) | `florast.train_classifier` and `florast.segment` |
| To draw labels on an image, in the browser | `florast.label_segmentation` and `florast.label_detection` |
| To detect your own objects in aerial photos | `florast.train_detector` and `florast.detect_objects` |

### Temporal composite of an index

```python
import florast

job = florast.composite(
    bbox=(-72.04, -34.52, -71.96, -34.46),               # west, south, east, north (degrees)
    datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
    output="ndvi_median.tif",
    index="ndvi",                                        # ndvi, ndwi, nbr, evi
    statistic="median",                                  # median, mean, min, max, count, p90…
    engine=florast.Engine(memory_mib=512),               # optional: memory limit
)
while not job.wait(0.5):          # returns immediately; the work runs in the background
    print(job.progress())
print(job.result())               # job.cancel() stops it at any time
```

To run the engine in a separate process (if it fails, the calling process stays alive):
`florast.isolated.composite(...)`, with the same parameters.

### Polygons and zonal statistics

```python
# Composite clipped to a polygon (no data outside it).
job = florast.composite(aoi="farm.geojson", datetime="2026-01-01T00:00:00Z/2026-01-31T23:59:59Z",
                        output="ndvi_farm.tif")

# Per-polygon statistics: count, sum, mean, min, max and standard deviation.
job = florast.zonal_stats("ndvi_median.tif", "paddocks.geojson", "ndvi_by_paddock.csv", band=1)
job.result()
rows = florast.read_zonal_csv("ndvi_by_paddock.csv")
```

The raster can be local or an `http(s)://` URL (tiled or striped GeoTIFF, uncompressed or
with Deflate, LZW, ZSTD or JPEG, such as drone orthomosaics). Polygons are given as GeoJSON (lon/lat or with an EPSG
code).

### Mosaics and LiDAR

```python
engine = florast.Engine(memory_mib=256)        # RAM FloRast may use

# Join rasters, for example the tiles of a drone orthomosaic.
florast.mosaic(["tile_1.tif", "tile_2.tif"], "orthomosaic.tif", engine=engine).result()

# LAS/LAZ point cloud → surface model, or terrain model from the ground points.
florast.lidar_to_raster(["cloud.laz"], "dsm.tif", resolution=1.0).result()
florast.lidar_to_raster(["cloud.laz"], "dtm.tif", resolution=1.0, statistic="mean", classes=[2]).result()
```

### Sentinel-2 super-resolution (machine learning)

You choose the resolution (10, 5 or 2.5 m) and the memory; the network works by blocks within the limit.

```python
region = dict(bbox=(-71.10, -34.45, -70.99, -34.36), datetime="2026-01-01T00:00:00Z/2026-02-28T23:59:59Z")
engine = florast.Engine(memory_mib=256)

florast.super_resolve("field_10m.tif", resolution=10, engine=engine, **region).result()  # all ten bands at 10 m
florast.super_resolve("field_5m.tif", resolution=5, engine=engine, **region).result()    # all ten bands at 5 m

# High-resolution indices, one per band (5 m unless resolution is given).
florast.super_resolve("fire_5m.tif", index=["nbr", "ndmi"], engine=engine, **region).result()
florast.super_resolve("ndvi_5m.tif", index="ndvi", engine=engine, **region).result()
```

No graphics card or PyTorch needed. The 5 m and 10 m networks were retrained for FloRast on 36 real scenes.
Measured on areas they never saw, against ordinary (cubic) enlargement: 20 m bands to 10 m, **60 to 62 % less
error**; NBR at 5 m, **21 to 36 % less**; NDVI at 5 m, **9 to 22 % less**. At 2.5 m (red, green, blue and near
infrared only) the gain is 0 to 4 %. The added detail is an estimate, not a measurement: the average of each
original pixel is preserved.

### GeoAI: label, train, segment and detect

The whole workflow inside FloRast, in Rust and on the CPU: **no PyTorch, no GDAL and no graphics card**.

```python
# 1. Label by hand in a browser panel: polygons (label_segmentation) or boxes (label_detection).
florast.label_segmentation("ortho.tif", "crowns.geojson", ["crown"]).result()
#    Or let FloRast propose the crowns, to correct them in that panel (class_property="class") or in QGIS.
florast.detect_trees("ortho.tif", "deepforest.safetensors", "crowns.geojson", shape="ellipse").result()

# 2. Train on your own images and polygons, then segment another image.
florast.train_segmenter([("ortho.tif", "crowns.geojson")], "crowns.safetensors").result()
florast.segment("other_ortho.tif", "crowns.safetensors", "crown_classes.tif").result()

# 3. Or adapt the detector to your objects (pines, palms, plants…) and use it.
florast.train_detector([("ortho.tif", "pines.geojson")], "pines.safetensors",
                       "deepforest.safetensors").result()
florast.detect_objects("other_ortho.tif", "pines.safetensors", "pines.geojson").result()

# 4. Or classify pixels with Random Forest or SVM: a few samples of each class are enough, and it trains in minutes or less.
florast.train_classifier([("sentinel2.tif", "samples.geojson")], "landcover.safetensors",
                         class_property="class").result()
florast.segment("sentinel2.tif", "landcover.safetensors", "landcover.tif").result()
```

![Burned area in Penco and Concepción, Chile, segmented with FloRast](https://raw.githubusercontent.com/Felipe-Flores-creator/FloRast_pruebas/main/resultados/area_quemada_penco/2_penco_lirquen.png)

*Penco and Concepción wildfire (Chile, January 2026): a network trained with FloRast on another fire and applied
here to Sentinel-2. IoU of 0.66 against the Copernicus map; a dNBR threshold gives 0.65.*

Adapting the detector with 160 photos raised the trees found from 26 % to 62 % on 60 photos from flights it never saw,
but 8 out of 10 boxes did not match a labelled tree (default threshold): review them, or raise `score_thresh`.

Random Forest and SVM do not always win: on real data, the linear SVM beat the network on tree crowns (IoU of 0.50 against
0.45), but on the fire both lost to a dNBR threshold (0.61 at best, against 0.65). See
[test 10](https://github.com/Felipe-Flores-creator/FloRast_pruebas/tree/main/pruebas/10_modelos_clasicos) (in Spanish).

The DeepForest weights (MIT license, about 130 MB) are downloaded separately: see the
[user guide](https://github.com/Felipe-Flores-creator/FloRast/blob/main/docs/en/USER_GUIDE.md). Training on a CPU is
slow, and with little data the gain can be small. Tests on real data, with their limits:
[FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas).

### Memory and speed

```python
engine = florast.Engine(profile="ahorro")       # "saver": 256 MB and 2 cores, slower
engine = florast.Engine(profile="equilibrado")  # "balanced", the default: half of the available RAM
engine = florast.Engine(profile="rapido")       # "fast": more cache memory, fewer repeated downloads

# Or with exact numbers (they override the profile):
engine = florast.Engine(memory_mib=1024, threads=4, cache_fraction=0.5)
```

Full user guide in English: <https://github.com/Felipe-Flores-creator/FloRast/blob/main/docs/en/USER_GUIDE.md>

### Public repository: code contributions welcome

FloRast's code is public: <https://github.com/Felipe-Flores-creator/FloRast>. Anyone can propose improvements:

1. Fork the repository and create a **branch** with your changes.
2. Open a pull request against the `main` branch, saying what changes and why.

For bugs, ideas or questions, open an [issue](https://github.com/Felipe-Flores-creator/FloRast/issues). Details are in
[CONTRIBUTING.en.md](https://github.com/Felipe-Flores-creator/FloRast/blob/main/CONTRIBUTING.en.md). Felipe Flores reviews
every proposal, and the history keeps the authorship of each contribution.

### Author and support

FloRast is created and maintained by **Felipe Flores Cuadra**, founder and developer. Contact and
voluntary contributions: felipe.ignacio.geo@gmail.com

### License

FloRast is released under the **[MIT](https://github.com/Felipe-Flores-creator/FloRast/blob/main/LICENSE)** license, the same as GDAL. You may use, modify,
distribute and sell it, including inside commercial and closed-source products.

**The condition is attribution:** every copy of FloRast, or product that includes it, must keep the
notice *"Copyright (c) 2026 Felipe Flores Cuadra"* and the license text. To mention it in documents,
credits or publications:

> This product uses FloRast, developed by Felipe Flores Cuadra.

It comes without warranty. Third-party components keep their own licenses ([THIRD_PARTY.md](https://github.com/Felipe-Flores-creator/FloRast/blob/main/THIRD_PARTY.md)).

Versions 0.0.1 to 0.0.3 were published under the previous license; MIT applies from 0.0.4 on.
