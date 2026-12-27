# FloRast

[English](README.md) | **Español**

Librería de Python, escrita en Rust, para procesar imágenes satelitales y de dron **dentro del límite de memoria que usted
elija**. No necesita GDAL ni PyTorch, y se integra en QGIS sin congelar ni cerrar la aplicación.

FloRast busca escenas Sentinel-2 en un catálogo STAC, las lee por partes desde la nube (COG),
las reproyecta a una grilla común (aunque crucen zonas UTM), calcula un índice espectral con
máscara de nubes y lo resume en el tiempo (mediana, media, percentiles…). Todo por bloques,
dentro de un límite de memoria fijo y con cancelación en milisegundos.

También hace **estadísticas zonales, mosaicos de ortofotos de dron, LiDAR (LAS/LAZ) a DSM y DTM,
superresolución de Sentinel-2 y GeoIA**: detección de árboles, segmentación y entrenamiento de modelos propios.

> **¿En qué se diferencia de GDAL? ¿Cuándo conviene uno u otro?** Ver
> [docs/FLORAST_Y_GDAL.md](docs/FLORAST_Y_GDAL.md).

Estado: **0.0.7, en desarrollo**. Probado en Windows 11 con QGIS 4.4. Paquete de Python en PyPI:
`pip install florast` (Windows de 64 bits).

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

### GeoIA: etiquetar, entrenar, segmentar y detectar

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
[README.md](README.md) y [docs/en/](docs/en/).

## Aportes de la comunidad

El repositorio es público y recibe aportes de código: haga un *fork*, cree una rama y abra un *pull
request* contra `main`. Para errores e ideas, un [issue](https://github.com/Felipe-Flores-creator/FloRast/issues).
Los pasos y las condiciones están en [CONTRIBUTING.md](CONTRIBUTING.md); cómo compilar y probar, en la
[guía de desarrollo](docs/GUIA_DE_DESARROLLO.md); quién decide, en
[GOVERNANCE.es.md](GOVERNANCE.es.md); y el trato que se espera, en el [código de conducta](CODE_OF_CONDUCT.es.md).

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
