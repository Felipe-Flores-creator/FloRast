# FloRast

**Español** | [English](README.en.md)

Motor ráster en Rust para imágenes satelitales a gran escala, integrable en QGIS **sin congelar
ni cerrar la aplicación**.

FloRast busca escenas Sentinel-2 en un catálogo STAC, las lee por partes desde la nube (COG),
las reproyecta a una grilla común (aunque crucen zonas UTM), calcula un índice espectral con
máscara de nubes y lo resume en el tiempo (mediana, media, percentiles…). Todo por bloques,
dentro de un límite de memoria fijo y con cancelación en milisegundos.

> **¿En qué se diferencia de GDAL? ¿Cuándo conviene uno u otro?** Ver
> [docs/FLORAST_Y_GDAL.md](docs/FLORAST_Y_GDAL.md).

Estado: **0.0.4, en desarrollo**. Probado en Windows 11 con QGIS 4.4. Paquete de Python en PyPI:
`pip install florast` (Windows de 64 bits).

## Uso desde Python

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

### Polígonos, sin GDAL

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
código EPSG). Mismo resultado que `gdal_rasterize` + NumPy y que las estadísticas zonales de QGIS
(ver `docs/STABILITY.md`).

### Mosaicos y LiDAR

```python
# Une imágenes o modelos de elevación, aunque tengan distinto CRS, resolución o sin dato.
job = florast.mosaic(["a.tif", "b.tif", "c.tif"], "mosaico.tif")

# LAS/LAZ a modelo de superficie (máximo) y de terreno (puntos de suelo).
job = florast.lidar_to_raster(["nube.laz"], "dsm.tif", resolution=1.0)
job = florast.lidar_to_raster(["nube.laz"], "dtm.tif", resolution=1.0,
                              statistic="mean", classes=[2])
```

La memoria no depende del número de archivos ni de puntos: cada bloque lee solo lo que lo toca.
Verificado contra `gdalwarp` y PDAL (ver `docs/STABILITY.md`).

### Superresolución de Sentinel-2 (aprendizaje automático)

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

### Elegir memoria y velocidad

```python
motor = florast.Engine(profile="ahorro")       # 256 MB y 2 núcleos: deja el equipo libre, más lento
motor = florast.Engine(profile="equilibrado")  # por defecto: la mitad de la RAM disponible
motor = florast.Engine(profile="rapido")       # más memoria para la caché: menos descargas repetidas

# O con números exactos (mandan sobre el perfil):
motor = florast.Engine(memory_mib=1024, threads=4, cache_fraction=0.5)

job = florast.composite(bbox=..., datetime=..., output="ndvi.tif", engine=motor)
print(motor.memory_peak, motor.cache_stats)    # pico de memoria y lecturas de teselas
```

Con más memoria se descarga menos y se termina antes (medido: 512 MiB → 1 GiB, de 117 s a 64 s y
4 veces menos datos; ver `docs/BENCHMARKS.md`).

## Uso desde QGIS

El complemento `qgis/florast_qgis` agrega al Processing Toolbox:

- **FloRast → Composición temporal de índice espectral (Sentinel-2)**: región por rectángulo o
  por capa de polígonos.
- **FloRast → Estadísticas zonales (memoria acotada)**: agrega a una copia de la capa de
  polígonos los campos `_count`, `_sum`, `_mean`, `_min`, `_max` y `_stdev`.

Por defecto corren en un proceso separado.

## Compilar

Requisitos: Rust ≥ 1.95 y, para la wheel de Python, `maturin` ≥ 1.16.

```
cargo test --workspace
.\crates\florast-py\build_wheel.ps1 -Maturin <maturin.exe> -Python <python.exe> -Out <carpeta>
```

## Documentación

| Documento | Contenido |
|---|---|
| [docs/GUIA_DE_USO.md](docs/GUIA_DE_USO.md) | Guía de uso de la librería de Python, con todos los comandos |
| [docs/FLORAST_Y_GDAL.md](docs/FLORAST_Y_GDAL.md) | Para qué sirve FloRast y comparación con GDAL |
| [docs/DESIGN.md](docs/DESIGN.md) | Diseño y registro de decisiones por fase |
| [docs/STABILITY.md](docs/STABILITY.md) | Pruebas de estabilidad (memoria, cancelación, QGIS) con resultados medidos |
| [docs/BENCHMARKS.md](docs/BENCHMARKS.md) | Mediciones de rendimiento |

La guía de uso, la comparación con GDAL y la licencia también están en inglés: ver
[README.en.md](README.en.md) y [docs/en/](docs/en/).

## Aportes de la comunidad

El repositorio es público y recibe aportes de código: haga un *fork*, cree una rama y abra un *pull
request* contra `main`. Para errores e ideas, un [issue](https://github.com/Felipe-Flores-creator/FloRast/issues).
Los pasos y las condiciones están en [CONTRIBUTING.md](CONTRIBUTING.md).

## Autor y soporte

FloRast es creado y mantenido por **Felipe Flores Cuadra**, fundador y desarrollador, de quien depende
todo su soporte y mantenimiento. Contacto: felipe.ignacio.geo@gmail.com

## Licencia

FloRast tiene licencia **[MIT](LICENSE)**, la misma de GDAL. Se puede usar, modificar, distribuir y
vender, también dentro de productos comerciales y cerrados.

**La condición es el reconocimiento:** toda copia de FloRast, o producto que lo incluya, debe conservar
el aviso *«Copyright (c) 2026 Felipe Flores Cuadra»* y el texto de la licencia. Para mencionarlo en
documentos, créditos o publicaciones:

> Este producto utiliza FloRast, desarrollado por Felipe Flores Cuadra.

Se entrega sin garantía. Los componentes de terceros mantienen sus licencias ([THIRD_PARTY.md](THIRD_PARTY.md)).

Las versiones 0.0.1 a 0.0.3 se publicaron con la licencia anterior; MIT rige desde la 0.0.4.

El **complemento de QGIS** (carpeta `qgis/`) es aparte y se publica con licencia **GPL versión 2 o
posterior** ([qgis/LICENSE](qgis/LICENSE)), como exige el repositorio oficial de complementos de QGIS.
