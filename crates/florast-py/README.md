# FloRast

Motor ráster en Rust para imágenes satelitales a gran escala, que se usa desde Python y QGIS
**sin congelar ni cerrar la aplicación**.

FloRast busca escenas Sentinel-2 en un catálogo STAC, las lee por partes desde la nube (COG),
las reproyecta a una grilla común (aunque crucen zonas UTM), calcula un índice espectral con
máscara de nubes y lo resume en el tiempo (mediana, media, percentiles…). Todo por bloques,
dentro de un límite de memoria fijo y con cancelación en milisegundos. No necesita GDAL.

Estado: **0.0.1, en desarrollo (alfa)**. Wheel para **Windows de 64 bits**, Python ≥ 3.10.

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

El ráster puede ser local o una URL `http(s)://` (GeoTIFF teselado sin compresión, Deflate, LZW,
ZSTD o JPEG, como los ortomosaicos de dron). Los polígonos van en GeoJSON (lon/lat o con
código EPSG).

## Memoria y velocidad

```python
motor = florast.Engine(profile="ahorro")       # 256 MB y 2 núcleos: deja el equipo libre, más lento
motor = florast.Engine(profile="equilibrado")  # por defecto: la mitad de la RAM disponible
motor = florast.Engine(profile="rapido")       # más memoria para la caché: menos descargas repetidas

# O con números exactos (mandan sobre el perfil):
motor = florast.Engine(memory_mib=1024, threads=4, cache_fraction=0.5)
```

## Autor y soporte

FloRast es creado y mantenido por **Felipe Flores**, fundador y desarrollador. Contacto,
licencias comerciales y aportes voluntarios: felipe.ignacio.geo@gmail.com

## Licencia

Licencia FloRast de uso libre no comercial y licencia comercial, versión 1.1. El texto completo
está en el archivo `LICENSE` incluido en el paquete y es el único que vale. En resumen:

- **Gratis** para uso personal, educativo, de investigación, en organizaciones sin fines de lucro,
  instituciones públicas, uso interno de empresas (incluso para producir análisis o informes que
  se venden) y en software de código abierto con licencia aprobada por la OSI.
- **Requiere licencia comercial pagada** incluirlo en un programa, producto o servicio (incluido
  SaaS o API) que se ofrece a terceros con fines de lucro.
- **No se puede** modificar, crear obras derivadas, venderlo ni reempaquetarlo.
- **En uso comercial** hay que incluir el reconocimiento: *"Este producto utiliza FloRast,
  desarrollado por Felipe Flores Cuadra (fundador y desarrollador)."*

Las librerías de terceros que usa FloRast mantienen sus propias licencias.
