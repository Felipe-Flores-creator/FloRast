# Guía de uso de FloRast en Python

**Español** | [English](en/USER_GUIDE.md)

Esta guía explica cómo usar FloRast como **librería de Python**: desde un script, la consola de
Python o un notebook (Jupyter, VS Code), sin QGIS. Incluye **todos los comandos** de la librería,
con sus opciones, y recetas listas para copiar.

Versión de FloRast: 0.0.6. Todos los ejemplos de esta guía se probaron con el paquete instalado con
`pip` en un entorno limpio. El mosaico, LiDAR y los GeoTIFF por franjas necesitan la versión 0.0.3 o
posterior.

---

## 1. Antes de empezar

### Qué se necesita

- Windows de 64 bits (probado en Windows 11).
- Python 3.10 o más nuevo (de python.org, Anaconda u otro).
- Internet, solo para las composiciones de imágenes satelitales (`florast.composite`). Las
  estadísticas por polígono sobre archivos del propio equipo no lo necesitan.
- **No** se necesita GDAL ni ninguna otra librería: FloRast trae todo dentro del paquete.

### Instalación

Se recomienda instalar FloRast en un **entorno virtual**: una carpeta con un Python propio para el
proyecto, que no se mezcla con otros programas. Abra **PowerShell** en la carpeta de su proyecto y
escriba, una línea a la vez:

```
python -m venv florast-env
.\florast-env\Scripts\Activate.ps1
python -m pip install florast
```

La primera línea crea el entorno, la segunda lo activa (aparece `(florast-env)` al inicio de la
línea) y la tercera instala FloRast. Para comprobar que quedó instalado:

```
python -c "import florast; print(florast.__version__)"
```

Debe mostrar el número de versión, por ejemplo `0.0.6`.

Otros comandos útiles:

| Para | Comando |
|---|---|
| Activar el entorno otra vez (cada vez que abre PowerShell) | `.\florast-env\Scripts\Activate.ps1` |
| Actualizar FloRast a la última versión | `python -m pip install --upgrade florast` |
| Ver la versión instalada | `python -m pip show florast` |
| Desinstalar | `python -m pip uninstall florast` |
| Salir del entorno | `deactivate` |

Si PowerShell no deja activar el entorno ("la ejecución de scripts está deshabilitada"), ejecute
una vez `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned` y vuelva a intentarlo. También puede
no activarlo y llamar a su Python directamente: `.\florast-env\Scripts\python.exe mi_script.py`.

### Dónde escribir los comandos

Hay tres formas, y en todas se escribe lo mismo:

1. **Un script.** Escriba el código en un archivo, por ejemplo `ndvi.py`, y ejecútelo desde
   PowerShell con `python ndvi.py`. Es la forma recomendada para trabajos que se repiten.
2. **La consola de Python.** Escriba `python` en PowerShell y luego los comandos, uno por uno.
   Sirve para probar. Se sale con `exit()`.
3. **Un notebook** (Jupyter, JupyterLab o VS Code). Elija como intérprete el Python del entorno
   `florast-env`.

---

## 2. La idea clave: cada comando devuelve un trabajo

FloRast **nunca deja esperando a su programa**. Las funciones que procesan (`composite` y
`zonal_stats`) vuelven de inmediato y entregan un **trabajo** (`Job`), que corre en segundo plano.
Con ese trabajo se puede:

| Comando | Qué hace |
|---|---|
| `job.result()` | Espera a que termine y entrega el resultado. Si falló, lanza el error |
| `job.wait(0.5)` | Espera como máximo 0,5 segundos. Devuelve `True` si ya terminó |
| `job.progress()` | Muestra el avance en ese momento, sin esperar |
| `job.cancel()` | Lo detiene en menos de un segundo y borra el archivo a medio escribir |

La forma más corta es pedir el resultado de inmediato:

```python
import florast

florast.zonal_stats("ndvi.tif", "potreros.geojson", "resultado.csv").result()
```

Y la forma con avance en pantalla:

```python
job = florast.zonal_stats("ndvi.tif", "potreros.geojson", "resultado.csv")
while not job.wait(0.5):          # cada medio segundo…
    print(job.progress())         # …muestra el avance
print(job.result())               # al final, el resultado
```

---

## 3. Primer ejemplo completo: NDVI de verano por potrero

Este script busca las imágenes Sentinel-2 del verano, calcula la mediana del NDVI sin nubes
recortada al predio y después el NDVI promedio de cada potrero. Necesita dos archivos GeoJSON:
el contorno del predio y los potreros (en QGIS: clic derecho en la capa → Exportar → Guardar
objetos como… → formato GeoJSON).

```python
import florast

# 1. Mediana del NDVI del verano, sin nubes, recortada al predio
job = florast.composite(
    aoi="predio.geojson",
    datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
    output="ndvi_verano.tif",
)
while not job.wait(1):
    avance = job.progress()
    print(f"{avance['stage']}: {avance['fraction']:.0%}")
print("Listo:", job.result()["path"])

# 2. Estadísticas por potrero
florast.zonal_stats("ndvi_verano.tif", "potreros.geojson", "ndvi_por_potrero.csv").result()

# 3. Leer la tabla
for fila in florast.read_zonal_csv("ndvi_por_potrero.csv"):
    print(fila["fid"], fila["_mean"])
```

El resultado son dos archivos: `ndvi_verano.tif`, que se abre en QGIS, ArcGIS o cualquier SIG, y
`ndvi_por_potrero.csv`, que se abre en Excel, en QGIS o con pandas.

---

## 4. Todos los comandos

### 4.1 `florast.composite`: composición temporal de un índice

Busca imágenes Sentinel-2 en un catálogo STAC, lee de la nube solo los pedazos necesarios, las
junta en una grilla común, calcula el índice con las nubes quitadas y lo resume en el tiempo.
Escribe un GeoTIFF (COG). Devuelve un `Job`.

```python
job = florast.composite(bbox=None, datetime=None, output=None, *, aoi=None, index="ndvi",
                        statistic="median", max_cloud=None, scl_exclude=None, utm_zone=None,
                        resolution=10.0, catalog=None, collection=None, skip_failed=False,
                        tile_size=512, deflate_level=6, engine=None, on_progress=None)
```

| Opción | Por defecto | Qué es |
|---|---|---|
| `bbox` | — | Rectángulo de la zona: `(oeste, sur, este, norte)` en grados (longitud, latitud). Dé `bbox` **o** `aoi`, no ambos |
| `aoi` | — | Polígono de la zona, archivo GeoJSON. La salida cubre su rectángulo envolvente y queda sin dato fuera del polígono |
| `datetime` | obligatorio | Rango de fechas: `"2025-12-01T00:00:00Z/2026-02-28T23:59:59Z"` (inicio/fin, en UTC) |
| `output` | obligatorio | Ruta del GeoTIFF de salida, por ejemplo `"ndvi.tif"` |
| `index` | `"ndvi"` | Índice: `"ndvi"` (vegetación), `"ndwi"` (agua), `"nbr"` (área quemada), `"evi"` (vegetación densa), `"gndvi"`, `"savi"`, `"ndre"`, `"ndmi"`, `"mndwi"`, `"ndbi"` (ver 4.11) |
| `statistic` | `"median"` | Resumen en el tiempo: `"median"`, `"mean"`, `"min"`, `"max"`, `"count"` (cuántas fechas válidas) o un percentil `"p10"`, `"p90"`… (de `p0` a `p100`) |
| `max_cloud` | sin límite | Descarta escenas con más de este porcentaje de nubes, por ejemplo `30` |
| `scl_exclude` | `(0, 1, 3, 8, 9, 10)` | Clases de la capa SCL de Sentinel-2 que se tratan como sin dato: sin dato, saturado, sombra de nube, nubes y cirros. `[]` = sin máscara de nubes |
| `utm_zone` | la del centro | Zona UTM de la grilla de salida (1 a 60) |
| `resolution` | `10.0` | Tamaño del píxel de salida, en metros |
| `catalog` | Earth Search | Dirección del catálogo STAC (`https://earth-search.aws.element84.com/v1`) |
| `collection` | `"sentinel-2-c1-l2a"` | Colección del catálogo |
| `skip_failed` | `False` | `True`: si una escena no se puede leer, la salta y lo anota en los avisos, en vez de detenerse |
| `tile_size` | `512` | Tamaño de las teselas del GeoTIFF de salida |
| `deflate_level` | `6` | Compresión de la salida, de `0` (sin comprimir) a `9` (máxima) |
| `engine` | motor compartido | Un `florast.Engine` para fijar memoria y núcleos (ver 4.4) |
| `on_progress` | — | Función que recibe el avance (ver la receta 5.3) |

La salida tiene **una banda**, tipo **Float32**, "sin dato" = **NaN**, en coordenadas **UTM WGS 84**
(EPSG 327xx en el hemisferio sur, 326xx en el norte).

### 4.2 `florast.zonal_stats`: estadísticas por polígono

Resume una banda de un ráster dentro de cada polígono de un GeoJSON y escribe un CSV con una fila
por polígono. Lee solo la parte del ráster que tocan los polígonos. Devuelve un `Job`.

```python
job = florast.zonal_stats(raster, zones, output, *, band=1, block_size=512, engine=None,
                          on_progress=None)
```

| Opción | Por defecto | Qué es |
|---|---|---|
| `raster` | obligatorio | GeoTIFF (por teselas o por franjas) o COG: ruta local o dirección `https://…`. Compresión: ninguna, Deflate, LZW, ZSTD o JPEG |
| `zones` | obligatorio | Archivo GeoJSON con polígonos o multipolígonos |
| `output` | obligatorio | Ruta del CSV de salida |
| `band` | `1` | Número de banda, contando desde 1 |
| `block_size` | `512` | Tamaño de los bloques de lectura, en píxeles |
| `engine` | motor compartido | Un `florast.Engine` (ver 4.4) |
| `on_progress` | — | Función que recibe el avance (ver la receta 5.3) |

Columnas del CSV:

| Columna | Qué es |
|---|---|
| `fid` | Número del polígono en el archivo, desde 0 |
| (atributos) | Los atributos de cada polígono, tal como vienen en el GeoJSON |
| `_count` | Píxeles válidos dentro del polígono |
| `_sum`, `_mean` | Suma y media |
| `_min`, `_max` | Mínimo y máximo |
| `_stdev` | Desviación estándar (poblacional, como QGIS) |

Un píxel cuenta si su **centro** cae dentro del polígono, la misma regla de `gdal_rasterize`. Si un
polígono no tiene píxeles válidos, sus estadísticas quedan vacías.

### 4.3 `florast.read_zonal_csv`: leer el CSV

```python
filas = florast.read_zonal_csv("ndvi_por_potrero.csv")
```

Devuelve una lista con un diccionario por polígono. `_count` viene como número entero y `_sum`,
`_mean`, `_min`, `_max` y `_stdev` como números decimales (o `None` si el polígono no tiene píxeles
válidos). Los atributos quedan como texto. Por ejemplo:

```
{'fid': '0', 'nombre': 'Potrero Norte', '_count': 10974, '_sum': 5046.87, '_mean': 0.4598,
 '_min': 0.0763, '_max': 0.8849, '_stdev': 0.1547}
```

Con pandas también se puede: `pandas.read_csv("ndvi_por_potrero.csv")`.

### 4.4 `florast.Engine`: memoria y núcleos

El motor decide **cuánta memoria** y **cuántos núcleos** del computador usa FloRast. Si no se da
ninguno, se usa un motor compartido con el perfil `"equilibrado"`.

```python
motor = florast.Engine(memory_mib=None, threads=None, cache_fraction=None, profile=None)
florast.composite(..., engine=motor)
```

| Opción | Qué es |
|---|---|
| `profile` | Forma simple de elegir: `"ahorro"`, `"equilibrado"` (por defecto) o `"rapido"` |
| `memory_mib` | Límite de memoria en MiB (1024 = 1 GB). FloRast nunca usa más |
| `threads` | Núcleos de cálculo |
| `cache_fraction` | Parte de la memoria que se guarda para no descargar dos veces lo mismo, de 0 a 1 |

| Perfil | Memoria | Núcleos | Para |
|---|---|---|---|
| `"ahorro"` | 256 MiB | 2 | Dejar el computador libre mientras trabaja. Es el más lento |
| `"equilibrado"` | la mitad de la RAM disponible | todos menos uno | Uso normal |
| `"rapido"` | la mitad de la RAM disponible | todos menos uno | Composiciones grandes desde la nube: guarda más pedazos y descarga menos |

Los números explícitos mandan sobre el perfil: `florast.Engine(profile="ahorro", memory_mib=512)`
usa 512 MiB y 2 núcleos.

Lo que se puede consultar del motor:

| Comando | Qué entrega |
|---|---|
| `motor.profile` | El perfil con que se creó |
| `motor.memory_limit` | El límite de memoria, en bytes |
| `motor.memory_used` | La memoria en uso ahora, en bytes |
| `motor.memory_peak` | La memoria máxima usada desde que se creó, en bytes |
| `motor.threads` | Los núcleos de cálculo |
| `motor.cache_bytes` | La memoria que ocupan los pedazos guardados, en bytes |
| `motor.cache_stats` | Contadores de lecturas: `loads`, `distinct`, `hits`, `misses`, `bytes`, `entries`. `loads / distinct` dice cuántas veces se leyó cada pedazo (1,0 = ninguno repetido) |
| `motor.clear_cache()` | Vacía los pedazos guardados y libera esa memoria |

### 4.5 `Job`: el trabajo en segundo plano

| Comando | Qué hace |
|---|---|
| `job.result()` | Espera el final y devuelve un diccionario: `path` (archivo escrito), `blocks` (bloques procesados), `elapsed` (segundos) y `stages` (segundos por etapa). Si falló, lanza el error; si se canceló, `florast.CancelledError` |
| `job.wait(segundos)` | Espera como máximo esos segundos (`None` = sin límite). `True` si terminó |
| `job.done` | `True` si ya terminó (bien, con error o cancelado) |
| `job.progress()` | Avance actual, sin esperar: `stage` (etapa), `fraction` (de 0 a 1), `blocks_done`, `blocks_total`, `elapsed` (segundos) y `eta` (segundos que faltan, o `None`) |
| `job.cancel()` | Pide detenerlo. Se detiene en menos de 1 s, libera la memoria y borra la salida a medias |
| `job.warnings()` | Lista de avisos, por ejemplo escenas saltadas con `skip_failed=True` |
| `job.report()` | Lo que FloRast averiguó al preparar el trabajo (ver abajo) |

`job.report()` en una composición: `items` (escenas encontradas), `days` (fechas usadas), `epsg`,
`width` y `height` (tamaño de la salida en píxeles), `bytes_read` y `requests` (lo descargado),
`warnings` y `manifest` (lista de escenas usadas, en JSON).

`job.report()` en estadísticas zonales: `features` (polígonos), `features_inside` (polígonos que
tocan el ráster), `width` y `height` (tamaño del ráster), `window` (parte leída), `vector_bytes`
(memoria de los polígonos), `bytes_read`, `requests` y `warnings`.

Si se borra el trabajo sin esperarlo (por ejemplo `del job`), se cancela.

### 4.6 `florast.isolated`: modo aislado

Hace lo mismo, pero el cálculo corre en **otro proceso** (`florast-worker.exe`, que viene dentro del
paquete). Si ese proceso fallara o se quedara sin memoria, su programa sigue funcionando y recibe un
error claro. Conviene en servidores, aplicaciones que no se pueden caer y complementos de QGIS.

```python
import florast.isolated

job = florast.isolated.composite(bbox=..., datetime=..., output=..., memory_mib=512, threads=4)
job = florast.isolated.zonal_stats("ndvi.tif", "potreros.geojson", "resultado.csv", memory_mib=128)
print(job.result())
```

- Acepta las mismas opciones que `florast.composite` y `florast.zonal_stats`, salvo `engine` y
  `on_progress`. En su lugar, `memory_mib` y `threads` fijan el motor del otro proceso.
- El trabajo tiene los mismos comandos (`result`, `wait`, `done`, `progress`, `cancel`, `warnings`)
  y además `job.kill()` (termina el proceso a la fuerza), `job.pid` (número del proceso) y
  `job.spawn_seconds` (lo que tardó en arrancar).
- `job.result()` incluye además `memory_limit`, `memory_peak` (memoria máxima que usó) y `report`.
- Si el proceso muere, se lanza `florast.isolated.WorkerError`, con `exit_code` y `stderr`.
- `florast.isolated.worker_path()` muestra dónde está el ejecutable. La variable de entorno
  `FLORAST_WORKER` permite usar otro.

### 4.7 Otros

| Comando | Qué es |
|---|---|
| `florast.__version__` o `florast.version()` | Versión instalada |
| `florast.DEFAULT_SCL_EXCLUDE` | Las clases SCL que se quitan por defecto: `(0, 1, 3, 8, 9, 10)` |
| `help(florast.composite)` | Ayuda de cualquier comando, dentro de Python |

### 4.8 Errores

Todos los errores de FloRast son del tipo `florast.FloRastError`, así que un solo `except` los
atrapa a todos. Cada uno tiene además su tipo propio:

| Error | Cuándo pasa |
|---|---|
| `florast.InvalidInputError` | Una opción no es válida: un índice que no existe, falta la zona, fechas mal escritas… |
| `florast.NotFoundError` | El archivo o la dirección no existe |
| `florast.FileError` | Problema con un archivo local: no existe el GeoJSON, sin permiso, disco lleno… |
| `florast.NetworkError` | Falla de internet o del catálogo, después de reintentar varias veces |
| `florast.CorruptFileError` | Un archivo está dañado o no es lo que dice ser |
| `florast.UnsupportedError` | Un formato que FloRast todavía no lee (por ejemplo, un TIFF con las bandas guardadas por separado) |
| `florast.OutOfMemoryError` | El trabajo no cabe en el límite de memoria. Se avisa **antes de empezar** |
| `florast.CancelledError` | El trabajo se canceló |
| `florast.InternalError` | Un defecto de FloRast. Por favor, avise al autor |
| `ValueError` | Un perfil de `Engine` que no existe |

### 4.9 `florast.mosaic`: unir varios rásters

Une varios GeoTIFF en un solo COG. Cada bloque lee solo los archivos que lo tocan, uno a uno: la
memoria no crece con el número de archivos ni con el tamaño del mosaico. Devuelve un `Job`.

```python
job = florast.mosaic(rasters, output, *, method="first", resampling="nearest", epsg=None,
                     resolution=None, bbox=None, nodata=None, tile_size=512, deflate_level=6,
                     engine=None, on_progress=None)
```

| Opción | Por defecto | Qué es |
|---|---|---|
| `rasters` | obligatorio | Lista de archivos, locales o `https://…`. Pueden tener distinto CRS, resolución y sin dato; deben tener las mismas bandas y el mismo tipo |
| `output` | obligatorio | Ruta del COG de salida |
| `method` | `"first"` | Qué queda donde hay varios: `"first"` (el primero de la lista), `"last"`, `"min"` o `"max"` |
| `resampling` | `"nearest"` | Para los que no calzan con la grilla de salida: `"nearest"`, `"bilinear"` (elevación, reflectancia) o `"cubic"` |
| `epsg`, `resolution` | los del primero | CRS y tamaño de píxel de la salida |
| `bbox` | todo | Recorte (oeste, sur, este, norte) en grados |
| `nodata` | el del primero que lo declare | Sin dato de la salida, y de los archivos que no declaran uno. Con bordes negros, use `nodata=0` |

Si ningún archivo declara sin dato, la salida usa 0 (NaN en decimales), y un 0 válido se guarda como
1 para no confundirlo con un hueco, como hace `gdalwarp`. El canal alfa se respeta: los bordes
transparentes no tapan a la imagen vecina. No iguala colores ni difumina las uniones.

### 4.10 `florast.lidar_to_raster`: nubes de puntos a ráster

Resume los puntos de uno o más archivos LAS o LAZ en las celdas de un COG. Devuelve un `Job`.

```python
job = florast.lidar_to_raster(files, output, *, resolution, statistic="max", attribute="z",
                              classes=None, returns="all", epsg=None, bounds=None,
                              tile_size=512, deflate_level=6, engine=None, on_progress=None)
```

| Opción | Por defecto | Qué es |
|---|---|---|
| `files` | obligatorio | Lista de archivos `.las` o `.laz` locales, todos en el mismo CRS |
| `output` | obligatorio | Ruta del COG de salida |
| `resolution` | obligatorio | Lado de la celda, en unidades del CRS (metros en UTM) |
| `statistic` | `"max"` | `"max"`, `"min"`, `"mean"`, `"count"` (puntos por celda) o `"density"` (puntos por unidad de superficie) |
| `attribute` | `"z"` | `"z"` (altura) o `"intensity"` |
| `classes` | todas menos ruido | Clases que se usan, p. ej. `[2]` (suelo). Sin indicarlas se descartan 7 y 18 (ruido) |
| `returns` | `"all"` | `"all"`, `"first"` o `"last"` |
| `epsg` | el del archivo | CRS, si el archivo no lo declara |
| `bounds` | todo | Recorte (xmin, ymin, xmax, ymax) en el CRS de los archivos |

- Los puntos marcados como descartados (*withheld*) no se usan.
- Una celda sin puntos queda sin dato: no se rellenan huecos. En un modelo de terreno de bosque denso,
  use una celda más grande.
- No clasifica: para el terreno, el archivo debe traer los puntos de suelo (clase 2).
- Usa **espacio temporal en disco** junto a la salida: 8 bytes por punto (8 GB por cada mil millones).
  Se borra siempre al terminar, fallar o cancelar.
- `job.report()` dice cuántos puntos hay de cada clase.

### 4.11 `florast.super_resolve`: superresolución de Sentinel-2

Afina la resolución con redes neuronales ya entrenadas, incluidas en el paquete. Necesita la versión 0.0.5 o posterior (5 m y redes propias).

```python
job = florast.super_resolve(output, *, resolution=None, index=None, bbox=None, datetime=None,
                            bands=None, max_cloud=None, scale=None, offset=None, catalog=None, collection=None,
                            tile_size=512, deflate_level=6, engine=None, on_progress=None)
```

| `resolution` | Entrada | Salida |
|---|---|---|
| `10` (por defecto sin `index`) | las diez bandas de 10 y 20 m | B02, B03, B04, B05, B06, B07, B08, B8A, B11, B12 a 10 m. Las cuatro de 10 m van sin cambios |
| `5` (por defecto con `index`) | las diez bandas | las diez, en el mismo orden, a 5 m. Con un índice que solo usa B02, B03, B04 o B08, bastan esas cuatro |
| `2.5` | B04, B03, B02 y B08 | las mismas cuatro, en ese orden, a 2,5 m |

La entrada se da de una de estas dos formas:

- Con `bbox` y `datetime`: usa la escena menos nubosa que cubre la región completa. `job.report()` dice cuál
  (`scene`, `datetime`, `cloud_cover`). `max_cloud` limita la nubosidad.
- Con `bands`: sus propios archivos o URL, de la misma escena. Agregando `bbox` se recorta.

```python
florast.super_resolve("lote_2m5.tif", resolution=2.5, bands={
    "B04": "T19HCB_B04_10m.tif", "B03": "T19HCB_B03_10m.tif",
    "B02": "T19HCB_B02_10m.tif", "B08": ("todas.tif", 4),      # (archivo, número de banda)
}).result()
```

**Índices en alta resolución.** Con `index`, la salida son índices calculados con las bandas ya afinadas (f32,
NaN sin dato): un nombre, o una lista y sale uno por banda, en ese orden. Todos salen a 10 y 5 m (5 m si no
indica `resolution`); los de la columna derecha, también a 2,5 m.

| `index` | Fórmula | Uso | ¿También a 2,5 m? |
|---|---|---|---|
| `"ndvi"` | (B08 − B04) / (B08 + B04) | vegetación | sí |
| `"gndvi"` | (B08 − B03) / (B08 + B03) | clorofila | sí |
| `"savi"` | 1,5 · (B08 − B04) / (B08 + B04 + 0,5) | vegetación con suelo a la vista | sí |
| `"evi"` | 2,5 · (B08 − B04) / (B08 + 6 · B04 − 7,5 · B02 + 1) | vegetación densa | sí |
| `"ndwi"` | (B03 − B08) / (B03 + B08) | agua | sí |
| `"nbr"` | (B08 − B12) / (B08 + B12) | área quemada | no |
| `"ndmi"` | (B08 − B11) / (B08 + B11) | humedad de la vegetación | no |
| `"ndre"` | (B08 − B05) / (B08 + B05) | vigor en cultivos densos | no |
| `"mndwi"` | (B03 − B11) / (B03 + B11) | agua junto a zonas urbanas | no |
| `"ndbi"` | (B11 − B08) / (B11 + B08) | zonas construidas | no |

```python
florast.super_resolve("ndvi_5m.tif", index="ndvi", bbox=..., datetime=...).result()
florast.super_resolve("fuego_10m.tif", index=["nbr", "ndmi"], resolution=10, bbox=..., datetime=...).result()
```

**Cuánto mejora**, frente a la ampliación común (interpolación cúbica), en zonas que la red no vio al entrenar.
Se empeoran imágenes reales y se comparan con las originales (ver `docs/STABILITY.md`):

| Producto | Menos error que la ampliación común |
|---|---|
| Bandas de 20 m a 10 m | **60 a 62 %** |
| NBR, NDMI y demás índices con SWIR, a 10 m | **44 a 72 %** |
| NBR a 5 m | **21 a 36 %** |
| NDVI a 5 m | **9 a 22 %** |
| Rojo, verde, azul e infrarrojo a 2,5 m | 0 a 4 % |

A 2,5 m la imagen se ve más nítida, pero aporta poca información nueva, y en ciudad el NDVI puede salir **peor**
que ampliado. Para medir, prefiera 5 o 10 m.

Tenga presente:

- El detalle añadido es **una estimación de la red, no una medición**. Sirve para ver mejor los bordes y
  trabajar con todas las bandas a 10 m; no para medir objetos que Sentinel-2 no alcanza a ver.
- El promedio de los píxeles finos dentro de cada píxel original es el valor original: las estadísticas
  por zona de las bandas no cambian. En los índices el promedio puede variar un poco, porque son cocientes.
- Solo vale para bandas originales de Sentinel-2 en su proyección UTM, no para un dron ni para un NDVI ya
  calculado: para un NDVI fino, dé las bandas y use `index`.
- La escala se lee del archivo. Si no la declara, se supone 0,0001 y `job.warnings()` avisa; `scale` y
  `offset` la fijan a mano.
- No quita nubes.
- **Memoria:** la red trabaja por bloques dentro del límite del `Engine`. Bastan 128 MiB para 2,5 m o para un NDVI a
  5 m, y 256 MiB para 10 m o las diez bandas a 5 m, sin importar el tamaño de la imagen.

### 4.12 `florast.segment`: clasificar cada píxel con un modelo

Aplica un modelo de segmentación (una U-Net) a un ráster completo y escribe un COG con la clase de cada
píxel. El modelo es un archivo `.safetensors` que trae adentro todo lo necesario: bandas, normalización y
nombres de las clases. Se entrena con `florast.train_segmenter` (ver 4.14) o con PyTorch
(`tools/ml-ref/unet.py` guarda el mismo formato). También aplica los modelos de `florast.train_classifier` (ver 4.17).

```python
print(florast.model_info("copas.safetensors"))
# {'arch': 'resunet', 'bands': 3, 'classes': ['fondo', 'copa'], 'tile': 128, ...}

job = florast.segment("orto.tif", "copas.safetensors", "copas_clases.tif")
job.result()
```

| Parámetro | Qué es |
|---|---|
| `raster` | Ráster de entrada (COG o GeoTIFF en mosaicos, local o `http(s)://`) |
| `model` | Modelo `.safetensors` de FloRast |
| `output` | COG de salida: clase `0, 1, …` por píxel y 255 donde no hay dato |
| `tile`, `overlap` | Tesela de trabajo y solape; por defecto los del modelo o 256, y 1/8 de la tesela |
| `probabilities=True` | En vez de la clase, una banda de probabilidad por clase |

- Trabaja por teselas con solape, y las mezcla con pesos suaves para que no se noten las uniones. El
  resultado es **el mismo para cualquier tamaño de bloque**, y la memoria queda dentro del `Engine`.
- `florast.model_info` lee solo la cabecera del archivo, sin cargar los pesos.

### 4.13 `florast.detect_trees`: detectar árboles con DeepForest

Corre el detector de árboles DeepForest (RetinaNet ResNet-50, pesos `weecology/deepforest-tree`,
licencia MIT) **en Rust, sin PyTorch**. Los pesos se bajan una vez (unos 130 MB) desde
`https://huggingface.co/weecology/deepforest-tree/resolve/main/model.safetensors`.

```python
det = florast.detect_trees("orto_10cm.tif", "model.safetensors", "arboles.geojson")
while not det.wait(1):
    print(det.progress())      # {'done': parches hechos, 'total': parches}
cajas = det.result()           # [{'x0', 'y0', 'x1', 'y1', 'score', 'class'}, ...]
```

| Parámetro | Por defecto | Qué es |
|---|---|---|
| `output` | ninguno | GeoJSON con un rectángulo por árbol, en las coordenadas del ráster |
| `score_thresh` | 0,1 | Puntaje mínimo (el de DeepForest) |
| `patch`, `patch_overlap` | el del modelo o 400, y 0,05 | Parches en que se recorre la foto, como `predict_tile` de DeepForest |
| `use_nodata` | `False` | Respetar el valor sin dato del ráster (ver abajo) |
| `shape` | `"box"` | `"ellipse"` dibuja en el GeoJSON una elipse por árbol, más parecida a una copa |

- Devuelve un `DetectJob`, que se usa como `Job`: `progress()`, `cancel()`, `done`,
  `wait()` y `result()`.
- La foto debe ser RGB de 8 bits (bandas 1, 2 y 3) y de alta resolución (DeepForest se entrenó con 10 cm).
- Por defecto **se ignora el valor sin dato**, igual que DeepForest: en fotos de 8 bits suele ser 255, que
  también es el blanco.
- Memoria: los pesos ocupan unos 130 MB y cada parche unos 300 MB de trabajo.
- La comparación con el DeepForest original sobre fotos reales está en la prueba 05 de
  [FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas).

### 4.14 `florast.train_segmenter`: entrenar un modelo con sus datos

Entrena una U-Net con sus imágenes y sus polígonos, en CPU y sin PyTorch. El archivo que guarda sirve
directamente para `florast.segment`. Necesita la versión 0.0.6 o posterior.

**Para etiquetar sin salir de FloRast**, use `florast.label_segmentation` (ver 4.16).

**Cómo etiquetar en QGIS:**

1. Abra la imagen y cree una capa de polígonos en el **mismo sistema de coordenadas**, con un atributo de texto
   para la clase, por ejemplo `tipo`.
2. Dibuje los objetos de una zona **completa**: todo lo que no tenga polígono se aprende como fondo, así que un
   árbol sin marcar le enseña a la red que eso no es un árbol. Si solo etiquetó una parte, recorte la imagen a ella.
3. Exporte la capa como GeoJSON, en el mismo sistema de coordenadas de la imagen.

**Para árboles, no parta de cero:** FloRast propone las copas y usted solo las corrige en QGIS (borrar, mover,
agregar las que falten). Cada elipse trae el atributo `class`, que se pasa como `class_property="class"`:

```python
florast.detect_trees("orto.tif", "model.safetensors", "copas.geojson", shape="ellipse").result()
```

```python
t = florast.train_segmenter([("orto.tif", "copas.geojson")], "copas.safetensors",
                            class_property="tipo", epochs=30)
while not t.wait(5):
    p = t.progress()
    print(p["stage"], f"{p['fraction']:.0%}", p["epochs"][-1:])
r = t.result()
print(r["test"])      # {'fondo': {'iou': …}, 'copa': {'iou': …, 'precision': …, 'recall': …}}

florast.segment("otra_orto.tif", "copas.safetensors", "copas_clases.tif").result()
```

| Parámetro | Por defecto | Qué es |
|---|---|---|
| `images` | obligatorio | Lista de `(ráster, etiquetas)`, o de `(ráster, etiquetas, "train")` con `"train"`, `"val"` o `"test"` en todas |
| `output` | obligatorio | Modelo `.safetensors` |
| `class_property` | ninguno | Atributo con la clase. Sin él hay una sola clase, `"objeto"`. La clase 0 siempre es `"fondo"` |
| `epochs`, `lr`, `batch` | 20, 0,001, 4 | Pasadas por los datos, tasa de aprendizaje inicial y recortes por paso |
| `chip`, `stride` | 128, la mitad | Lado de los recortes y distancia entre ellos, en píxeles |
| `block` | 4 × `chip` | Lado de los bloques que se reparten entre entrenamiento, validación y prueba |
| `val_fraction`, `test_fraction` | 0,2 y 0,2 | Parte de los bloques para validación y prueba |
| `keep_unlabeled` | 1,0 | Fracción de los recortes sin polígonos que se usan para entrenar |
| `class_weights` | todas 1 | Peso de cada clase, el fondo primero: `[1, 3]` hace que perder un objeto cueste más |
| `base`, `depth` | 16, 3 | Tamaño de la U-Net simple |
| `resnet` | ninguno | `18` o `34`: usa una ResNet como encoder; es más grande y más lenta |
| `init` | ninguno | Modelo FloRast de la misma forma y clases para seguir entrenándolo, o un encoder preentrenado con `resnet` |
| `seed` | 0 | Misma semilla, mismo reparto de datos y mismos pesos iniciales (hasta la 0.0.6, solo el reparto) |

- **Las métricas de `test` son de zonas que la red no vio.** Si la imagen es chica pueden faltar bloques, y
  FloRast avisa: agregue imágenes o baje `block`.
- Se guarda el modelo de la época con mejor validación, y se va guardando durante el entrenamiento: si cancela
  con `t.cancel()`, queda el mejor hasta ese momento.
- La memoria sale del `Engine`. Si el lote no cabe, falla antes de empezar y dice cuál es el lote máximo.
- **Es lento en CPU**: con 12 fotos de 400 × 400 píxeles, 40 épocas tomaron 61 minutos en un servidor de 4 núcleos.
- **Con pocos datos no espere milagros**: en esa misma prueba (la 04 de
  [FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas)) la red ganó por poco a un simple índice de verdor.

### 4.15 `florast.train_detector`: entrenar un detector con sus datos

Ajusta el detector de árboles a sus objetos (pinos, palmas, plantas…) con sus fotos y polígonos. Parte de los
pesos de DeepForest (ver 4.13) o de otro detector de FloRast, y sirve para `florast.detect_objects`, que es la misma
función que `detect_trees`. Necesita la versión 0.0.6 o posterior.

```python
t = florast.train_detector([("orto.tif", "pinos.geojson")], "pinos.safetensors", "model.safetensors",
                           class_property="tipo", epochs=10)
r = t.result()
print(r["test_before"])   # el detector original en sus fotos de prueba
print(r["test"])          # el suyo: {'map': …, 'precision': …, 'recall': …, 'objects': …, 'detected': …}

florast.detect_objects("otra_orto.tif", "pinos.safetensors", "pinos_detectados.geojson").result()
```

| Parámetro | Por defecto | Qué es |
|---|---|---|
| `images`, `output`, `class_property` | — | Como en `train_segmenter` (4.14). No hay clase `"fondo"` |
| `init` | obligatorio | Pesos de DeepForest o un detector de FloRast |
| `chip`, `stride`, `block` | 400, la mitad, 2 × `chip` | Recortes, paso entre ellos y bloques de la división, en píxeles |
| `min_size` | 800 | Lado al que se amplía cada recorte. Menos es más rápido, pero pierde los objetos chicos |
| `epochs`, `lr` | 10, 0,0001 | Pasadas por los datos y tasa de aprendizaje inicial |
| `iou` | 0,5 | Cuánto debe calzar una caja para contar como acierto al medir |
| `val_fraction`, `test_fraction`, `keep_unlabeled`, `seed` | como en 4.14 | División de los datos |

- Las fotos deben ser RGB de 8 bits. De cada polígono se usa el rectángulo que lo encierra.
- **Compara antes y después** en zonas que no vio. Si ninguna época mejora al modelo de partida, guarda el de partida
  y `epoch` vale 0.
- Solo se ajusta la parte que ubica y clasifica; la que extrae los rasgos queda fija. Por eso cabe en CPU, pero no
  sirve para imágenes muy distintas de una foto aérea en color.
- **Qué esperar** (prueba 06 de [FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas)): con 160 fotos
  de 40 × 40 m y 5 épocas, en 60 fotos de vuelos que no vio, encontró 442 de 708 árboles; DeepForest sin ajustar, 183.
  Pero también marcó 1.745 cajas que no calzan con un árbol etiquetado (antes, 998). Suba `score_thresh` si prefiere
  menos cajas de más, aunque perderá algunos árboles. Tomó 3 horas en un servidor de GitHub, sin tarjeta gráfica.

### 4.16 `florast.label_segmentation` y `florast.label_detection`: etiquetar a mano

Abren un panel en el navegador para dibujar sobre la imagen las etiquetas con que se entrena: **polígonos** para
segmentación y **cajas** para detección. Necesitan una versión posterior a la 0.0.6.

```python
r = florast.label_segmentation("orto.tif", "copas.geojson", ["pino", "maleza"]).result()
florast.train_segmenter([("orto.tif", r["output"])], "copas.safetensors",
                        class_property=r["class_property"]).result()

r = florast.label_detection("orto.tif", "pinos.geojson", ["pino"]).result()
florast.train_detector([("orto.tif", r["output"])], "pinos.safetensors", "model.safetensors",
                       class_property=r["class_property"]).result()
```

Lo mismo desde la terminal, sin escribir código:

```
python -m florast label-segmentation orto.tif copas.geojson --classes pino,maleza
python -m florast label-detection orto.tif pinos.geojson --classes pino
```

| Parámetro | Por defecto | Qué es |
|---|---|---|
| `raster` | obligatorio | GeoTIFF o COG, local o `http(s)://`, con código EPSG |
| `output` | `<imagen>_etiquetas.geojson` | Dónde se guarda. Si ya existe, se abre para corregirlo |
| `classes` | `"objeto"` | Nombres de las clases. En el panel se pueden agregar más |
| `class_property` | `"clase"` | Atributo del GeoJSON que guarda la clase |
| `bands` | `(1, 2, 3)` | Bandas que se ven como rojo, verde y azul, desde 1. En el panel se pueden cambiar |
| `open_browser` | `True` | Con `False` no abre el navegador: la dirección queda en `.url` |

**En el panel:**

- **Polígono:** clic por clic, y doble clic o Enter para cerrar; o arrastre para dibujar a mano alzada.
  **Caja:** arrastre de una esquina a la otra.
- La rueda acerca y aleja; el botón derecho mueve la imagen. Teclas `1` a `9`: clase. `D`, `S` y `M`: dibujar,
  seleccionar y mover. `Supr` borra, `Ctrl+Z` deshace.
- Al seleccionar una forma se puede mover, cambiar de clase o corregir sus puntos.

**Conviene saber:**

- **Se guarda solo** a medida que dibuja. Si corrige un archivo que ya existía, el original queda al lado, con `.bak`.
- La función vuelve de inmediato con un `LabelSession`; `result()` espera a que pulse «Terminar» y devuelve `output`,
  `class_property`, `objects` y `classes`.
- La imagen se lee por partes, así que sirven mosaicos y escenas grandes. Si el archivo no tiene *overviews* (los que
  escribe FloRast no las tienen), la vista completa tarda más en aparecer la primera vez.
- Nada sale de su equipo: el panel solo escucha en `127.0.0.1`.
- **Todo lo que no marque se aprende como fondo.** De un mosaico grande no basta con etiquetar una parte: recorte la
  imagen a la zona que etiquetó por completo.
- Para corregir lo que propone `detect_trees`, use `class_property="class"`.

### 4.17 `florast.train_classifier`: Random Forest y SVM

Clasifica cada píxel a partir de **unas pocas muestras de cada clase**, sin red neuronal. Se entrena en segundos o pocos
minutos y el modelo se aplica con el mismo `florast.segment` (4.12). Necesita una versión posterior a la 0.0.6.

```python
t = florast.train_classifier([("sentinel2.tif", "muestras.geojson")], "cobertura.safetensors",
                             class_property="clase", indices=[(8, 4), (3, 8)])
r = t.result()
print(r["test"])          # {'bosque': {'iou': …, 'f1': …}, 'agua': …}
print(r["importance"])    # qué variables pesaron más (solo Random Forest)
print(r["warnings"])

florast.segment("sentinel2.tif", "cobertura.safetensors", "cobertura.tif").result()
```

**Cuál usar.** En la [prueba 10](https://github.com/Felipe-Flores-creator/FloRast_pruebas/tree/main/pruebas/10_modelos_clasicos),
con datos reales y las opciones por defecto, ninguno ganó siempre:

| Caso | Random Forest | SVM RBF | SVM lineal | U-Net | Método simple |
|---|---|---|---|---|---|
| Cobertura de suelo, 11 clases, Sentinel-2 (exactitud) | **64 %** | 57 % | 56 % | no se probó | 51 % (promedio más cercano) |
| Copas de árboles, foto aérea (IoU) | 0,35 | 0,40 | **0,50** | 0,45 | 0,42 (verdor ExG) |
| Área quemada, Sentinel-2 (IoU) | 0,61 | 0,59 | 0,52 | **0,66** | 0,65 (dNBR) |

- **Varias coberturas en una imagen satelital:** empiece con Random Forest. Las clases escasas o parecidas entre sí
  salieron mal.
- **Objetos en fotos de dron o avión:** pruebe también `model="svm", kernel="linear"` con `texture_radius`.
- **Si un índice ya separa lo que busca** (área quemada, agua), un umbral puede bastar: en el incendio fue mejor que los tres.
- **SVM RBF con muchas clases es muy lenta de aplicar:** 48 minutos para 18 millones de píxeles, frente a 3 minutos de
  Random Forest y 5 segundos de la lineal.
- Entrenar toma poco: pruebe los tres con `val_fraction=0.2` y compare `r["val"]`. Deje `r["test"]` para medir el que eligió.

| Parámetro | Por defecto | Qué es |
|---|---|---|
| `images`, `output`, `class_property` | — | Como en `train_segmenter` (4.14) |
| `model` | `"random_forest"` | O `"svm"` |
| `unlabeled` | `"ignore"` | Lo que no tiene polígono no se usa. Con `"background"` es la clase `"fondo"`, y hay que etiquetar zonas completas |
| `indices` | ninguno | Índices que se agregan a las bandas: `(8, 4)` es (b8 − b4) / (b8 + b4), con las bandas del archivo desde 1; `"exg"` es el verdor de una foto RGB |
| `texture_radius` | ninguno | Agrega la media y la desviación alrededor de cada píxel: `[2, 6]` usa radios de 2 y 6 píxeles |
| `samples_per_class` | 5.000 (2.000 con RBF) | Máximo de píxeles por clase para entrenar |
| `class_weights` | todas 1 | Peso de cada clase |
| `trees`, `max_depth`, `min_leaf` | 100, sin límite, 1 | Solo Random Forest |
| `kernel`, `c`, `gamma` | `"rbf"`, 1, 1 / n.º de variables | Solo SVM. `gamma` solo con `"rbf"` |
| `block` | según la imagen | Lado de los bloques que se reparten entre entrenamiento, validación y prueba |
| `val_fraction`, `test_fraction` | 0 (0,2 con SVM), 0,2 | Parte de los bloques para validación y prueba. La SVM usa la validación para calcular probabilidades |
| `seed` | 0 | Misma semilla, mismo modelo |

- **Reparta las muestras por toda la imagen.** Si todas quedan juntas, no alcanzan para separar entrenamiento y prueba.
- La clase se decide píxel por píxel, así que el mapa sale más moteado que con una red.
- Los índices suponen bandas sin desfase. Los productos Sentinel-2 L2A desde 2022, y los anteriores
  reprocesados en la Colección 1, suman 1.000 a cada valor: réstelo antes.

---

## 5. Recetas

### 5.1 NDVI de un rectángulo

```python
import florast

florast.composite(
    bbox=(-72.04, -34.52, -71.96, -34.46),          # oeste, sur, este, norte
    datetime="2026-01-01T00:00:00Z/2026-01-31T23:59:59Z",
    output="ndvi_enero.tif",
).result()
```

### 5.2 Otro índice, otro resumen y menos nubes

```python
florast.composite(
    aoi="humedal.geojson",
    datetime="2025-06-01T00:00:00Z/2025-08-31T23:59:59Z",
    output="agua_invierno.tif",
    index="ndwi",          # agua
    statistic="p90",       # percentil 90 en vez de la mediana
    max_cloud=40,          # descarta escenas con más de 40 % de nubes
    resolution=20,         # píxeles de 20 m: archivo 4 veces más chico
).result()
```

### 5.3 Ver el avance y cancelar con Ctrl+C

`job.result()` no se puede interrumpir con Ctrl+C mientras espera. Para poder cancelar desde la
terminal, espere con `job.wait()` en un ciclo:

```python
import florast

job = florast.composite(aoi="predio.geojson",
                        datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
                        output="ndvi_verano.tif")
try:
    while not job.wait(1):
        p = job.progress()
        eta = f", faltan {p['eta']:.0f} s" if p["eta"] else ""
        print(f"{p['stage']}: {p['fraction']:.0%}{eta}")
    print(job.result())
except KeyboardInterrupt:
    job.cancel()
    print("Cancelado")
```

Otra forma: dar una función en `on_progress`. FloRast la llama a lo más 10 veces por segundo:

```python
def mostrar(p):
    print(f"{p['stage']}: {p['fraction']:.0%}")

florast.zonal_stats("ndvi.tif", "potreros.geojson", "resultado.csv", on_progress=mostrar).result()
```

### 5.4 Un mapa por mes

```python
import florast

meses = {"diciembre": ("2025-12-01", "2025-12-31"),
         "enero": ("2026-01-01", "2026-01-31"),
         "febrero": ("2026-02-01", "2026-02-28")}
motor = florast.Engine(profile="rapido")
for nombre, (inicio, fin) in meses.items():
    florast.composite(aoi="predio.geojson",
                      datetime=f"{inicio}T00:00:00Z/{fin}T23:59:59Z",
                      output=f"ndvi_{nombre}.tif", engine=motor).result()
    print("Listo", nombre)
```

### 5.5 Incendio: NBR antes y después, por predio

FloRast entrega el NBR de cada fecha y las estadísticas por predio; la diferencia se calcula en
Python con las dos tablas:

```python
import florast

periodos = {"antes": "2025-12-01T00:00:00Z/2025-12-31T23:59:59Z",
            "despues": "2026-02-15T00:00:00Z/2026-03-15T23:59:59Z"}
for nombre, fechas in periodos.items():
    florast.composite(aoi="zona_incendio.geojson", datetime=fechas, index="nbr",
                      output=f"nbr_{nombre}.tif").result()
    florast.zonal_stats(f"nbr_{nombre}.tif", "predios.geojson", f"nbr_{nombre}.csv").result()

antes = florast.read_zonal_csv("nbr_antes.csv")
despues = florast.read_zonal_csv("nbr_despues.csv")
for a, d in zip(antes, despues):
    if a["_mean"] is not None and d["_mean"] is not None:
        print(a["fid"], "dNBR =", round(a["_mean"] - d["_mean"], 3))
```

Como referencia, en la escala del USGS un dNBR sobre 0,27 indica severidad moderada o alta.

### 5.6 Estadísticas sobre un ráster en internet

FloRast lee directamente una dirección `https://…` de un COG, sin descargarlo entero; solo baja la
parte que cubren los polígonos. Sirve, por ejemplo, para ortomosaicos de dron publicados en
OpenAerialMap:

```python
florast.zonal_stats("https://servidor.ejemplo/ortomosaico.tif", "parcelas.geojson",
                    "parcelas.csv", band=1).result()
```

### 5.7 Controlar la memoria

```python
import florast

motor = florast.Engine(memory_mib=512, threads=2)
job = florast.composite(aoi="predio.geojson",
                        datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
                        output="ndvi.tif", engine=motor)
job.result()
print("Memoria máxima usada:", motor.memory_peak // 2**20, "MiB de", motor.memory_limit // 2**20)
s = motor.cache_stats
if s["distinct"]:
    print("Lecturas por pedazo:", round(s["loads"] / s["distinct"], 2))
print("Descargado:", job.report()["bytes_read"] // 2**20, "MiB")
```

Con más memoria, FloRast descarga menos veces lo mismo y termina antes; con menos, tarda más, pero
nunca pasa del límite.

### 5.8 Atrapar los errores

```python
import florast

try:
    florast.zonal_stats("ndvi.tif", "potreros.geojson", "resultado.csv").result()
except florast.FileError as e:
    print("Revise los archivos:", e)
except florast.NetworkError as e:
    print("Sin conexión, intente más tarde:", e)
except florast.FloRastError as e:
    print("No se pudo:", e)
```

### 5.9 Modo aislado en un programa que no se puede caer

```python
import florast.isolated

job = florast.isolated.composite(aoi="predio.geojson",
                                 datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
                                 output="ndvi.tif", memory_mib=512)
try:
    print(job.result())
except florast.isolated.WorkerError as e:
    print("El proceso de cálculo falló, pero este programa sigue:", e.exit_code)
```

### 5.10 Unir los tiles de un ortomosaico de dron

Muchos programas de fotogrametría entregan el ortomosaico partido en varios GeoTIFF. Se unen así, con
el límite de memoria que usted elija:

```python
import glob
import florast

motor = florast.Engine(memory_mib=256)          # RAM que puede usar FloRast
tiles = sorted(glob.glob("entrega_dron/*.tif"))
job = florast.mosaic(tiles, "ortomosaico.tif", engine=motor)
while not job.wait(1):
    print(f"{job.progress()['fraction']:.0%}")
print(job.result(), job.warnings())
```

Medido con 4 tiles RGBA de 6000 × 6000 píxeles (549 MiB sin comprimir), por franjas con LZW:

| Límite | Memoria que agregó el proceso | Tiempo |
|---|---|---|
| 64 MiB | 57 a 62 MiB | 13 s |
| 128 MiB | 98 MiB | 10 s |
| 256 MiB | 155 MiB | 10 s |

El resultado es idéntico al de `gdalwarp` en los tres casos. Tenga en cuenta:

- Los tiles deben estar **georreferenciados**. FloRast une ortomosaicos ya generados; no arma un
  ortomosaico desde las fotos originales del vuelo (eso lo hace Metashape, Pix4D u OpenDroneMap).
- Si los bordes son negros en vez de transparentes, agregue `nodata=0`.
- Si el límite es muy chico para esos archivos, el trabajo falla con `OutOfMemoryError` y dice cuánta
  memoria necesita. Suba el límite; con franjas o teselas chicas también ayuda `tile_size=256`.

---

## 6. Formatos

| | Formato |
|---|---|
| Entrada ráster | GeoTIFF (por teselas o por franjas) o COG, local o `https://`. Compresión: ninguna, Deflate, LZW, ZSTD o JPEG |
| Entrada vectorial | GeoJSON con polígonos o multipolígonos, en longitud/latitud (WGS 84) o con su código EPSG en el miembro `crs` (el que escribe QGIS al exportar) |
| Catálogo de imágenes | STAC; probado con Sentinel-2 L2A de Earth Search (`sentinel-2-c1-l2a`) |
| Entrada LiDAR | LAS 1.0 a 1.4 y LAZ, locales |
| Salida ráster | COG. Composición: una banda Float32 en UTM WGS 84, sin dato = NaN. Mosaico: las bandas y el tipo de los archivos. LiDAR: Float32 (conteo: entero) |
| Salida de estadísticas | CSV en UTF-8, una fila por polígono |
| Fechas | Rango `inicio/fin` en formato `AAAA-MM-DDThh:mm:ssZ` (UTC) |

FloRast escribe el archivo de salida **al final y de una vez**: si el trabajo falla o se cancela, no
queda un archivo a medias.

---

## 7. Lo que todavía no hace

- Solo Windows de 64 bits.
- Desde Python hay diez operaciones: composición temporal, estadísticas por polígono, mosaico, LiDAR
  a ráster, superresolución, segmentación, detección de objetos, entrenamiento de ambas y
  lectura de modelos. No hay todavía pendiente, reclasificación ni álgebra entre rásters.
- Polígonos solo en GeoJSON (un shapefile o GeoPackage se convierte en QGIS).
- No hay mediana ni percentiles por polígono.
- El modo aislado (`florast.isolated`) no incluye todavía el mosaico, LiDAR ni la superresolución.
- LiDAR: no clasifica puntos, no rellena huecos y no escribe LAS/LAZ. El mosaico no aplica máscaras
  internas de GeoTIFF (avisa si hay una).
- No lee GeoTIFF con las bandas guardadas por separado (*planar*), ni comprimidos en franjas de más de
  32 MiB cada una, ni otros formatos (JPEG2000, NetCDF, HDF…). Para eso, GDAL.
- La búsqueda de imágenes está probada solo con Sentinel-2 de Earth Search.

---

## 8. Licencia y contacto

FloRast es creado y mantenido por **Felipe Flores Cuadra**, fundador y desarrollador. Tiene licencia
**MIT**, la misma de GDAL: se puede usar, modificar, distribuir y vender, también en productos
comerciales. La condición es conservar el aviso de autoría de Felipe Flores Cuadra y el texto de la
licencia (archivo `LICENSE`) en toda copia de FloRast o producto que lo incluya.

Contacto y aportes voluntarios: felipe.ignacio.geo@gmail.com
