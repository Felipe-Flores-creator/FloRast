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

Estado: **0.0.3, en desarrollo**. Probado en Windows 11 con QGIS 4.4. Paquete de Python en PyPI:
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

FloRast es creado y mantenido por **Felipe Flores**, fundador y desarrollador, de quien depende
todo su soporte y mantenimiento. Contacto: felipe.ignacio.geo@gmail.com

## Licencia

[Licencia FloRast de uso libre no comercial y licencia comercial 1.2](LICENSE). En resumen (el
texto que vale es el de `LICENSE`; [LICENSE.en.md](LICENSE.en.md) es solo una traducción de
referencia al inglés):

- **Gratis** para uso personal, educativo, de investigación, en organizaciones sin fines de lucro,
  instituciones públicas, uso interno de empresas (incluso para producir análisis o informes que
  se venden) y en software de código abierto con licencia aprobada por la OSI.
- **Requiere licencia comercial pagada** incluir FloRast en un programa, producto o servicio
  (incluido SaaS o API) que se ofrece a terceros con fines de lucro.
- **No se puede** modificar, crear obras derivadas, venderlo ni reempaquetarlo, salvo para
  proponer cambios al repositorio oficial (ver [CONTRIBUTING.md](CONTRIBUTING.md)).
- **En uso comercial** hay que incluir el reconocimiento: *"Este producto utiliza FloRast,
  desarrollado por Felipe Flores Cuadra (fundador y desarrollador)."*
- **Licencias comerciales y aportes voluntarios**: escribir a felipe.ignacio.geo@gmail.com.

El **complemento de QGIS** (carpeta `qgis/`) es aparte y se publica con licencia **GPL versión 2 o
posterior** ([qgis/LICENSE](qgis/LICENSE)), como exige el repositorio oficial de complementos de
QGIS. Las librerías de terceros que usa FloRast mantienen sus propias licencias.
