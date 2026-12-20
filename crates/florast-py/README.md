# FloRast

**Español** | [English](#english)

Motor ráster en Rust para imágenes satelitales a gran escala, que se usa desde Python y QGIS
**sin congelar ni cerrar la aplicación**.

FloRast busca escenas Sentinel-2 en un catálogo STAC, las lee por partes desde la nube (COG),
las reproyecta a una grilla común (aunque crucen zonas UTM), calcula un índice espectral con
máscara de nubes y lo resume en el tiempo (mediana, media, percentiles…). Todo por bloques,
dentro de un límite de memoria fijo y con cancelación en milisegundos. No necesita GDAL.

Estado: **0.0.4, en desarrollo (alfa)**. Wheel para **Windows de 64 bits**, Python ≥ 3.10.

## Instalación

```
pip install florast
```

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

```python
region = dict(bbox=(-71.10, -34.45, -70.99, -34.36), datetime="2026-01-01T00:00:00Z/2026-02-28T23:59:59Z")
motor = florast.Engine(memory_mib=256)         # la red también respeta este límite

# Las diez bandas a 10 m: las de 20 m (borde rojo, SWIR) se afinan guiadas por las de 10 m.
florast.super_resolve("campo_10m.tif", resolution=10, engine=motor, **region).result()

# Rojo, verde, azul e infrarrojo cercano, de 10 m a 2,5 m.
florast.super_resolve("campo_2m5.tif", resolution=2.5, engine=motor, **region).result()
```

No necesita tarjeta gráfica ni instalar PyTorch. Medido frente a la interpolación cúbica: a 10 m, entre
**44 y 49 % menos error**; a 2,5 m, bordes más nítidos pero solo **0 a 4 % menos error**. El detalle añadido es
una estimación, no una medición: el promedio de cada píxel original se conserva.

Con `index` se obtiene directamente el índice en alta resolución (uno o varios, uno por banda):

```python
florast.super_resolve("ndvi_2m5.tif", index="ndvi", engine=motor, **region).result()            # 2,5 m
florast.super_resolve("fuego_10m.tif", index=["nbr", "ndmi"], engine=motor, **region).result()  # 10 m
```

`ndvi`, `gndvi`, `savi`, `evi` y `ndwi` llegan a 2,5 m; `nbr`, `ndmi`, `ndre`, `mndwi` y `ndbi`, a 10 m. A 10 m
la ganancia es grande (**6 a 53 % menos error** que ampliar el índice); a 2,5 m es pequeña (2 a 4 %) y en ciudad
puede no haberla.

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

Status: **0.0.4, under development (alpha)**. Wheel for **64-bit Windows**, Python ≥ 3.10.

```
pip install florast
```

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

```python
region = dict(bbox=(-71.10, -34.45, -70.99, -34.36), datetime="2026-01-01T00:00:00Z/2026-02-28T23:59:59Z")
engine = florast.Engine(memory_mib=256)        # the network respects this limit too

# All ten bands at 10 m: the 20 m ones (red edge, SWIR) are refined using the 10 m ones as a guide.
florast.super_resolve("field_10m.tif", resolution=10, engine=engine, **region).result()

# Red, green, blue and near infrared, from 10 m to 2.5 m.
florast.super_resolve("field_2m5.tif", resolution=2.5, engine=engine, **region).result()
```

No graphics card or PyTorch needed. Measured against cubic interpolation: at 10 m, **44 to 49 % less
error**; at 2.5 m, sharper edges but only **0 to 4 % less error**. The added detail is an estimate, not a
measurement: the average of each original pixel is preserved.

With `index` you get the index itself at high resolution (one or several, one per band):

```python
florast.super_resolve("ndvi_2m5.tif", index="ndvi", engine=engine, **region).result()          # 2.5 m
florast.super_resolve("fire_10m.tif", index=["nbr", "ndmi"], engine=engine, **region).result()  # 10 m
```

`ndvi`, `gndvi`, `savi`, `evi` and `ndwi` reach 2.5 m; `nbr`, `ndmi`, `ndre`, `mndwi` and `ndbi`, 10 m. At 10 m
the gain is large (**6 to 53 % less error** than enlarging the index); at 2.5 m it is small (2 to 4 %) and there
may be none in cities.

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
