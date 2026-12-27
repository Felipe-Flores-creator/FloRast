# ¿Qué es FloRast, por qué conviene y en qué se diferencia de GDAL y otras herramientas?

**Español** | [English](en/FLORAST_AND_GDAL.md)

Este documento explica, primero en palabras simples, qué es FloRast, en qué es mejor y para qué
sirve; después lo compara con GDAL punto por punto. Distingue siempre entre lo **medido** en este
proyecto (con su fuente) y lo que es **diseño o cálculo**.

Estado: versión 0.0.7, en desarrollo (Fases 0 a 5 de 6, más la parte vectorial). Probado en
Windows 11 con QGIS 4.4.0 (GDAL 3.13.3).

---

## 1. En palabras simples

**Qué es.** FloRast es un programa (un "motor") que procesa imágenes satelitales grandes. Se usa
desde Python o desde QGIS, como un algoritmo más del Processing Toolbox.

**De dónde viene el nombre.** FloRast junta dos palabras: **Flor** y **Rast**, de *ráster* (una
imagen hecha de píxeles, cuadraditos con un valor cada uno). La idea viene de la **fotosíntesis**:
una flor recibe la luz del sol y la transforma en la energía que necesita para vivir. FloRast hace
algo parecido: recibe la luz que miden los satélites, guardada en imágenes ráster, y la transforma
en **información útil**: índices como el NDVI, mapas sin nubes y estadísticas por predio. Y hay una
coincidencia: el NDVI, el índice que más calcula FloRast, se usa justamente para medir qué tan activa
está la vegetación, es decir, cuánta fotosíntesis está haciendo.

**Cómo lo hace: pétalo por pétalo.** La forma habitual de procesar una imagen satelital es
ponerla entera sobre la mesa (la memoria del computador) y después trabajar; si no cabe, todo se cae
(el programa se cierra o el computador se pone lento). FloRast la trabaja por partes, como los
pétalos de una flor: toma **un pétalo a la vez** (un bloque de 512 × 512 píxeles), lo procesa,
guarda el resultado y lo suelta. Antes de
empezar, el usuario dice cuánta mesa hay (por ejemplo, 256 MB) y FloRast **nunca usa más que eso**,
sea la imagen chica o del tamaño de una región entera.

**Qué hace hoy:**

1. Busca imágenes Sentinel-2 en un catálogo de internet (STAC) por región y fechas.
2. Lee de la nube solo los pedazos que necesita (no descarga escenas completas).
3. Las junta en una misma grilla, aunque vengan de zonas UTM distintas.
4. Calcula un índice (NDVI, NDWI, NBR, EVI), quita las nubes y lo resume en el tiempo (por ejemplo,
   la mediana del verano).
5. Recorta con un polígono (un predio, una comuna, una cuenca).
6. Calcula estadísticas por polígono (media, mínimo, máximo… del NDVI de cada potrero).
7. Une rásters en un mosaico, por ejemplo los tiles de un ortomosaico de dron.
8. Convierte nubes de puntos LiDAR (LAS/LAZ) en modelos de superficie o de terreno.

Todo esto **sin GDAL**: FloRast está escrito en Rust y no depende de bibliotecas de C. Lee y
escribe GeoTIFF/COG, que GDAL, QGIS, ArcGIS y cualquier SIG abren normalmente.

## 2. ¿En qué es mejor?

Comparado con GDAL, QGIS y odc-stac, FloRast sobresale en **seis aspectos concretos**, y en cada
uno hay una medición que lo respalda:

| Aspecto | En palabras simples | Lo medido |
|---|---|---|
| **1. Memoria** | Nunca usa más memoria que la que se le da, aunque el área crezca | Región mediana con límite de 256 MiB: pico real de **217,5 MiB**. El mismo cálculo con un script de GDAL + NumPy necesitaría **más de 3 GB** (cálculo) |
| **2. QGIS no se congela ni se cierra** | El trabajo pesado corre aparte; el mapa sigue respondiendo y, si el motor fallara, QGIS sigue abierto | Atraso de QGIS mientras calcula: **3 ms** (igual que sin trabajo). Al matar el motor a la fuerza, QGIS siguió funcionando |
| **3. Cancelar al instante** | El botón "Cancelar" funciona de verdad, en cualquier etapa | **37–60 ms** desde QGIS, sin dejar archivos a medias |
| **4. Todo en un paso** | Buscar, leer, reproyectar, quitar nubes, calcular y resumir: una sola llamada | 296 escenas, 2 zonas UTM, 3 bandas por escena → un solo algoritmo |
| **5. Mismo resultado que GDAL** | No hay que elegir entre cuidar la memoria y la exactitud | Composición: **100 % idéntica bit a bit** a GDAL + NumPy. Estadísticas zonales: **301/301 polígonos idénticos** a GDAL + NumPy y **294/294** (válidos) a QGIS |
| **6. No necesita GDAL** | Se instala como un paquete de Python de 8 MB, sin bibliotecas de C | Funciona en un Python sin GDAL; en QGIS convive con el GDAL de QGIS |

**Y además, rápido.** Estadísticas de 301 polígonos: FloRast **0,14 s** dentro de QGIS, contra
**2,58 s** del algoritmo nativo de QGIS y 2,3 s de GDAL + NumPy. Ortomosaico de dron: **1,4 s** contra
8,4 s. Corridas únicas en el mismo equipo: sirven como orientación (detalle en la sección 4).

## 3. Las pruebas: pequeña, mediana y grande

La misma tarea en tres tamaños: la **mediana del NDVI del verano 2025-26 sin nubes**, con imágenes
Sentinel-2 leídas desde la nube, en un portátil de 8 GB de RAM. El área crece **casi 200 veces** y la
memoria de FloRast **nunca pasa del límite** que se le fija.

| Prueba | Área | Escenas | Límite | Memoria real | Tiempo | Resultado comparado |
|---|---|---|---|---|---|---|
| Pequeña | 756 × 689 px (0,5 Mpx) | 46 | 256 MiB | **139 MiB** | 77 s | **100 % idéntico bit a bit** a GDAL + NumPy y a odc-stac |
| Mediana | 2856 × 3411 px (9,7 Mpx) | 92 | 256 MiB | **217,5 MiB** | 21 min | Máscara idéntica a odc-stac; en la zona revisada, igual a GDAL + NumPy en 260 901 de 260 902 píxeles |
| Grande | 9463 × 10776 px (102 Mpx) | 146 | 1 GiB | **911 MiB** | 38,5 min | Máscara idéntica y **99,998 %** de píxeles iguales en una zona ya comparada con GDAL |

### La grande: media Región de O'Higgins en 38 minutos con 1 GB

La mediana del NDVI del verano 2025-26 sobre la **mitad oeste de la Región de O'Higgins**
(91 × 105 km, **102 millones de píxeles**, 146 escenas Sentinel-2, dos zonas UTM), leída desde la
nube, tardó **38,5 minutos** en un portátil, con un límite de 1 GB: el uso real de memoria llegó a
911 MB y nunca pasó del límite. Una zona de esa salida que ya se había comparado contra GDAL dio la
misma máscara y el 99,998 % de los píxeles idénticos.

### Tú eliges memoria y velocidad

```python
motor = florast.Engine(profile="ahorro")       # 256 MB y 2 núcleos: deja el equipo libre
motor = florast.Engine(profile="equilibrado")  # por defecto
motor = florast.Engine(profile="rapido")       # más memoria para no descargar dos veces lo mismo
motor = florast.Engine(memory_mib=1024, threads=4)   # o números exactos
```

Más memoria significa menos descargas repetidas y menos tiempo. Medido en la misma zona: con
512 MB tardó 117 s y bajó 2,5 GB; con 1 GB, 64 s y 0,6 GB, con el mismo resultado píxel a píxel.

### También con fotos de dron

FloRast lee ortomosaicos de dron guardados como GeoTIFF con compresión JPEG, el formato
habitual en OpenAerialMap. Probado con un cañaveral en Uberaba, Brasil (99 millones de píxeles a
9,4 cm, CC-BY 4.0, GJS Consultoria e Projetos): estadísticas de 105 parcelas de 100 × 100 m en
**1,4 s con 128 MB**; el mismo cálculo con GDAL + NumPy tardó 8,4 s y cargó ≈ 1 GB. El conteo de
píxeles por parcela es idéntico; la media difiere a lo más 0,24 %, porque cada programa descomprime
JPEG con redondeos un poco distintos (el 92,5 % de los valores sale idéntico).

Si el ortomosaico viene **partido en tiles**, `florast.mosaic` los une dentro del límite de memoria.
Medido con 4 tiles RGBA de 6000 × 6000 píxeles (549 MiB sin comprimir): con un límite de 64 MiB, el
proceso agregó entre 57 y 62 MiB y tardó 13 s, con un resultado idéntico al de `gdalwarp`.

### Y nubes de puntos LiDAR

`florast.lidar_to_raster` resume los puntos LAS/LAZ por celda (máximo, mínimo, media, conteo o
densidad). Con 4 millones de puntos y un límite de 16 MiB usó 5,7 MiB; el resultado coincide con PDAL
(salvo los puntos que caen justo en la línea entre dos celdas, que cada programa asigna distinto).
Usa 8 bytes de disco temporal por punto. Probado casi solo con nubes sintéticas.

## 4. FloRast frente a otras herramientas

FloRast se comparó contra las herramientas que se usan hoy para el mismo trabajo: **GDAL + NumPy**
(el script clásico en Python), **odc-stac** (una de las librerías de Python más usadas para cargar
imágenes de catálogos STAC) y los **algoritmos nativos de QGIS**. Todas las cifras vienen de las
pruebas del proyecto (`BENCHMARKS.md`, `STABILITY.md`, `DESIGN.md`).

### Lo que ofrece cada una

| | FloRast | GDAL + NumPy (script) | odc-stac + xarray | QGIS nativo |
|---|---|---|---|---|
| Funciona sin GDAL | **Sí** | No | No (usa rasterio, que usa GDAL) | No |
| Composición temporal desde un catálogo STAC en una sola llamada | **Sí** | No: buscar, recortar cada banda, apilar y calcular, en un script propio | Carga en una llamada; la mediana se calcula aparte con xarray | No, sin complementos |
| Límite total de memoria fijado por el usuario | **Sí**: imágenes, cálculo, polígonos y resultados | No: solo la caché de GDAL | No hay un límite total | No: solo la caché de GDAL |
| Protege al programa que lo usa (corre en otro proceso) | **Sí** (modo aislado) | Las herramientas de GDAL sí; los scripts, no | No: corre dentro de tu programa | No: corre dentro de QGIS |
| Instalación | **`pip install florast`**: un paquete de 8,5 MB, sin dependencias | Bibliotecas de C (PROJ, libtiff, curl…) más NumPy | pip con rasterio, xarray, dask y más paquetes | Instalador de QGIS |

### Composición temporal: mismo resultado, con una fracción de la memoria

| Región mediana (9,7 Mpx, 92 escenas) | FloRast | GDAL + NumPy | odc-stac |
|---|---|---|---|
| Memoria | **217,5 MiB reales** (límite 256 MiB) | Más de 3 GB solo en arreglos (cálculo) | Sin límite total |
| Resultado | **Referencia** | Igual a FloRast (zona revisada: 260 901 de 260 902 píxeles) | Máscara idéntica; 99,48 % de píxeles iguales |
| Pasos para el usuario | **1 llamada** | Script propio de varios pasos | Carga + cálculo con xarray |

La pequeña diferencia con odc-stac en la región mediana no está en FloRast: se rastreó a cómo
odc-stac remuestrea algunas bandas, y ahí FloRast coincide con GDAL. En la región pequeña, las tres
dan exactamente lo mismo.

### Estadísticas por polígono: hasta 23 veces más rápido, con el mismo resultado

| 2300 × 1700 px, 301 polígonos | FloRast | GDAL + NumPy | QGIS nativo |
|---|---|---|---|
| Tiempo | **0,10 s** en Python · **0,14 s** dentro de QGIS | 2,3 s | 2,58 s |
| Resultado | **Referencia** (límite de 64 MiB) | **301/301 idénticos** | **294/294 válidos idénticos**; el único distinto es un polígono inválido |

En resumen: **23 veces** más rápido que GDAL + NumPy y **18 veces** más rápido que QGIS nativo en
estadísticas por polígono; con el ortomosaico de dron, **6 veces** más rápido que GDAL + NumPy y con
**8 veces** menos memoria (1,4 s con un límite de 128 MB, frente a 8,4 s y cerca de 1 GB). Tiempos de
una corrida en el mismo equipo, con los archivos ya en disco: sirven como orientación.

### Estabilidad: QGIS sigue respondiendo

| Medido dentro de QGIS 4.4 | FloRast | Criterio |
|---|---|---|
| Atraso del mapa mientras calcula | **3 ms** (igual que sin trabajo) | menos de 100 ms |
| Cancelar | **37–60 ms**, sin archivos a medias | menos de 1 s |
| Matar a la fuerza el proceso de cálculo | **QGIS sigue abierto** y el algoritmo vuelve a funcionar | QGIS vivo |
| 12 ejecuciones seguidas | **La memoria de QGIS no crece** | sin crecimiento |

## 5. ¿Para qué serviría?

Para cualquier trabajo que combine **muchas imágenes en el tiempo** o **áreas grandes** en un
computador común, por ejemplo un portátil de 8 GB:

| Quién | Para qué | Cómo |
|---|---|---|
| Agricultura | Vigor del cultivo de cada potrero en el verano | Mediana del NDVI recortada al predio, y estadísticas por potrero |
| Incendios | Severidad de un incendio por comuna o por predio | NBR antes y después; estadísticas zonales de la diferencia |
| Recursos hídricos | Superficie con agua en embalses y humedales | NDWI por mes; conteo de píxeles por polígono |
| Forestal y conservación | Seguimiento de la vegetación en áreas protegidas | Composiciones por temporada y estadísticas por unidad |
| Consultoras y municipios | Informes por región sin servidores ni equipos caros | El mismo flujo en un portátil, con memoria acotada |
| Desarrolladores de complementos de QGIS | Cálculo pesado sin arriesgar la sesión del usuario | El modo aislado: el motor corre en otro proceso |
| Servidores y notebooks en la nube | Procesar sin instalar GDAL | `pip install` de un paquete sin dependencias de C |

Ejemplo completo, "NDVI de verano por potrero", en dos llamadas:

```python
import florast

florast.composite(aoi="predio.geojson",
                  datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
                  output="ndvi_verano.tif").result()
florast.zonal_stats("ndvi_verano.tif", "potreros.geojson", "ndvi_por_potrero.csv").result()
```

En QGIS: **FloRast → Composición temporal** (con la capa del predio como región) y luego
**FloRast → Estadísticas zonales (memoria acotada)**.

---

# Comparación técnica con GDAL

## 6. El problema

Un ejemplo real del proyecto (el "caso emblemático"): la mediana del NDVI del verano 2025-2026
(diciembre a febrero) sobre la Región de O'Higgins, sin nubes.

- La búsqueda en el catálogo STAC de Earth Search devuelve **296 escenas** Sentinel-2.
- La región cae en **dos zonas UTM** (18S y 19S): hay que reproyectar a una grilla común.
- Cada escena trae varias bandas por separado (rojo, infrarrojo cercano, clasificación de escena
  SCL para enmascarar nubes), en archivos COG en Amazon S3.
- Cada banda de 10 m pesa unos 240 MB sin comprimir; leer todo serían del orden de 130 GB
  (cálculo de la Fase 0, `DESIGN.md` §3).

Con las herramientas habituales hay dos caminos, y los dos tienen costos:

1. **Herramienta por herramienta en QGIS** (descargar, `gdalwarp`, calculadora ráster,
   estadísticas por celda): son decenas de pasos manuales y muchos archivos intermedios.
2. **Un script de Python con GDAL y NumPy** (como el que usa este proyecto como referencia,
   `tests/reference/compare_emblematic.py`): funciona, pero carga en memoria los arreglos completos
   de cada día. Si el área crece, la memoria crece con ella, y el script corre dentro del proceso de
   Python que lo llama (en la consola de QGIS, dentro de QGIS).

FloRast hace todo el flujo en **una sola llamada**, por bloques, con memoria acotada:

```python
import florast

job = florast.composite(
    bbox=(-72.04, -34.52, -71.96, -34.46),               # oeste, sur, este, norte
    datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
    output="ndvi_mediana.tif",
    engine=florast.Engine(memory_mib=256),               # nunca usa más de 256 MiB
)
while not job.wait(0.5):          # la llamada anterior volvió de inmediato
    print(job.progress())         # etapa, fracción, tiempo restante
print(job.result())               # o job.cancel() en cualquier momento
```

En QGIS, lo mismo está en el Processing Toolbox como **FloRast → Composición temporal de índice
espectral (Sentinel-2)**.

## 7. Comparación con GDAL, punto por punto

### 7.1 Qué es cada uno

| | GDAL | FloRast |
|---|---|---|
| Qué es | Biblioteca general de lectura, escritura y transformación de datos geoespaciales | Motor para un flujo concreto: STAC → COG en la nube → reproyección y mosaico → cálculo por bloques → COG |
| Formatos ráster | 138 controladores en GDAL 3.13.3 (medido en la instalación de QGIS 4.4) | Lee GeoTIFF/COG con Deflate, LZW, ZSTD y JPEG; escribe COG |
| Lenguaje | C y C++, con muchas dependencias de C (PROJ, libtiff, curl…) | Rust, sin dependencias de C obligatorias |
| Madurez | Décadas de uso; base de QGIS, ArcGIS, R, Python geoespacial | Versión 0.0.7, en desarrollo |
| Búsqueda STAC | Sí: controladores `STACIT` y `STACTA` (presentes en GDAL 3.13.3) | Sí, propia y mínima (búsqueda paginada, con reintentos) |
| Composición temporal (mediana, percentiles por píxel a lo largo del tiempo) | No como operación propia: se arma con NumPy, xarray o pasos manuales | Sí, integrada y por bloques |

Conclusión: para convertir formatos, recortar, reproyectar un archivo o cualquier operación
general, **GDAL es la herramienta correcta**. FloRast apunta al trabajo de muchas escenas en la
nube combinadas en el tiempo.

### 7.2 Memoria

| | GDAL (+ NumPy) | FloRast |
|---|---|---|
| Qué se limita | La caché de bloques de GDAL (`GDAL_CACHEMAX`). En este equipo, el valor por defecto es 395 MiB, un 5 % de la RAM (medido) | **Todo**: teselas leídas, bloques intermedios, reproyección, salida pendiente de escribir |
| Arreglos de NumPy del script | Sin límite: los decide el script | No hay arreglos completos: se trabaja por bloques (512×512 por defecto) |
| Si no alcanza | El sistema operativo o `malloc` fallan; el proceso puede morir | Espera a que se libere memoria (*backpressure*). Si un solo bloque no cabe, lo avisa **antes de empezar**, con un mensaje claro |

Ejemplo con números. Región mediana del caso emblemático: 2 856 × 3 411 píxeles, 20 días con datos.

- **Script de referencia GDAL + NumPy** (cálculo, no medición): guarda un arreglo `float64` por día
  (78 MB cada uno). Juntar los 20 días para `nanmedian` copia la serie completa: **más de 3 GB**
  solo en esos arreglos. La región completa de O'Higgins (unos 19 000 × 13 000 píxeles) necesitaría
  del orden de 2 GB **por día**: no cabe en un equipo de 8 GB sin partir el trabajo a mano.
- **FloRast** (medido, `STABILITY.md` Fase 4): la misma región con 256 MiB de presupuesto, **pico
  real de memoria 217,5 MiB**. El tamaño de la región no cambia el costo por bloque, solo el tiempo.

Partir el trabajo en bloques también se puede hacer con GDAL y un script propio (o con dask). Es
justamente lo que FloRast automatiza: calcula cuánta memoria necesita cada bloque, incluidas las
lecturas de varias escenas reproyectadas, y no lanza un bloque si no cabe.

### 7.3 Estabilidad dentro de QGIS

Aquí hay que ser justos con GDAL. **Las herramientas de GDAL del Processing Toolbox de QGIS ya
corren en un proceso separado**: QGIS lanza `gdalwarp`, `gdal_translate`, etc. como programas
externos (`QgsBlockingProcess`, en `gdalprovider/gdal_utils.py` de QGIS 4.4). Si una se cae, QGIS
informa "Process was unexpectedly terminated" y sigue funcionando, y se pueden cancelar.

Las diferencias aparecen en otros dos casos:

| Situación | Con GDAL | Con FloRast |
|---|---|---|
| Un flujo de varios pasos (decenas de escenas, varias bandas, índice, máscara, mediana) | Cada paso es una herramienta aparte, o un script de Python que corre **dentro** del proceso de QGIS (consola, script de Processing, complemento) | Una sola tarea. Por defecto corre en un proceso trabajador separado (`florast-worker`); también puede correr dentro de QGIS sin congelarlo |
| Memoria durante el flujo | La de cada herramienta, más los arreglos del script | Un presupuesto único para todo el flujo |
| Un fallo nativo dentro de un script en proceso | Puede cerrar QGIS | En modo aislado muere solo el trabajador. Dentro del proceso, los errores de Rust se convierten en excepciones de Python y nunca cruzan como un cierre |
| Cancelar | Las herramientas de GDAL sí se pueden cancelar; un `numpy.nanmedian` en curso no | En cualquier etapa (búsqueda, apertura, lectura, cálculo), en milisegundos |
| El hilo que llama (si es el de la interfaz, QGIS se congela) | El script ocupa el hilo que lo ejecuta hasta terminar; correrlo en segundo plano (`QgsTask`) queda a cargo de quien lo escribe | La llamada vuelve de inmediato; todo el trabajo corre en hilos propios con el GIL de Python liberado (medido: otro hilo de Python se atrasa 1 ms en el p99) |

Medido en QGIS 4.4 (`STABILITY.md`, Fase 5), con el mapa moviéndose y clics simulados mientras
FloRast calcula:

| Prueba | Resultado |
|---|---|
| Atraso del bucle de eventos de QGIS (lo que se siente como "congelado") | p99 de 3,1 a 3,4 ms y máximo de 7,4 ms, igual que sin trabajo (criterio: p99 < 100 ms) |
| Cancelar desde Processing | 37–60 ms, sin archivos a medias |
| Matar a la fuerza el proceso trabajador | QGIS sigue funcionando y muestra un error claro; el algoritmo vuelve a funcionar después |
| 12 ejecuciones seguidas en la misma sesión | la memoria de QGIS no crece |

### 7.4 Exactitud: ¿da lo mismo que GDAL?

Sí, y se comprobó contra GDAL en cada paso (`DESIGN.md` §10 sexies):

| Comparación | Resultado medido |
|---|---|
| Reproyección frente a `gdalwarp -et 0` (transformación exacta), escena de la zona 18 a la 19, 4,2 Mpx | Máscara idéntica. Bilineal y cúbico: 99,99 % idéntico, diferencias de **1 DN** (redondeo). Vecino más cercano: 7 píxeles distintos, todos **empates** a menos de 3·10⁻⁶ px del borde entre dos píxeles |
| Mosaico de dos zonas UTM frente a `gdalwarp` | Igual que arriba: máscara idéntica, diferencias de 1 DN |
| Caso emblemático completo (subregión de 756×689 px, 46 escenas, 4 teselas MGRS) frente a GDAL + NumPy | **100 % idéntico bit a bit** (520 884 / 520 884 píxeles) |
| La misma subregión frente a odc-stac (otra herramienta de referencia) | **100 % idéntico bit a bit** |

Dos detalles:

- Contra `gdalwarp` **con su aproximación por defecto** (`-et 0,125`) coincide menos, porque las
  dos herramientas aproximan la reproyección de forma distinta (ambas dentro de 0,125 píxeles).
  Por eso la comparación se hace contra la transformación exacta.
- FloRast reproyecta con `proj-core`, una biblioteca en Rust, y no con PROJ (la de GDAL). En
  casos de empate exacto pueden elegir el píxel vecino; es la causa de esos pocos píxeles
  distintos con vecino más cercano.

### 7.5 Velocidad

**Todavía no hay una comparación formal de velocidad con GDAL**: es parte de la Fase 6. Lo que se
midió hasta ahora (`BENCHMARKS.md`):

- NDVI de una escena Sentinel-2 completa (10 980 × 10 980) desde disco: 28 s con 1 hilo y unos
  6,5 s con 15 hilos. El 76 % del tiempo es comprimir la salida.
- Con presupuestos de memoria muy chicos, FloRast es **lento a propósito**: en la región mediana
  con 256 MiB tardó 21 minutos, y 1 188 s de ellos fueron esperas para no pasarse de memoria.
  odc-stac hizo lo mismo en 148 s, pero sin límite de memoria. No es una comparación justa.
- Con más memoria la caché evita descargar dos veces la misma tesela: en una zona de 2094×1077 px,
  de 117 s y 2,5 GB (512 MiB) a 64 s y 0,6 GB (1 GiB). La mitad oeste de O'Higgins (102 Mpx) tardó
  38,5 min con 1 GiB.

### 7.6 Polígonos: recorte y estadísticas zonales

| | GDAL / QGIS | FloRast |
|---|---|---|
| Formatos vectoriales | Decenas (OGR): GeoPackage, shapefile, GeoJSON… | GeoJSON (lon/lat o con código EPSG). En QGIS, cualquier capa se convierte sola |
| Recorte por polígono | `gdalwarp -cutline`, un paso aparte | Parte de la composición (`aoi`): sin archivo intermedio |
| Estadísticas zonales | `QgsZonalStatistics` en QGIS; con GDAL, rasterizar y NumPy | `zonal_stats`: una pasada por bloques, solo la parte del ráster que cubren los polígonos |
| Memoria | La del ráster que se lee (con NumPy, el arreglo completo) | Bloques dentro del límite; geometrías y resultados reservados en el mismo presupuesto (como máximo ¼) |
| Estadísticos | QGIS además tiene mediana, mayoría, variedad… | Conteo, suma, media, mín., máx. y desviación estándar (los que se calculan con memoria constante) |

Exactitud (medida, `STABILITY.md`, "Parte vectorial"): misma regla del centro del píxel que
`gdal_rasterize`. 301/301 polígonos idénticos a GDAL + NumPy (en UTM y en lon/lat). 294/294
polígonos válidos idénticos al algoritmo nativo de QGIS. El único caso distinto es un polígono
inválido (autointersectado), donde QGIS (GEOS) y GDAL resuelven distinto, y FloRast coincide con
GDAL.

## 8. Cuándo usar cada uno

| Necesito… | Usar |
|---|---|
| Convertir, recortar, reproyectar o comprimir un ráster | GDAL (`gdal_translate`, `gdalwarp`) |
| Trabajar con formatos distintos de GeoTIFF/COG (HDF, NetCDF, JPEG2000, ECW, MrSID…) | GDAL |
| Un índice o una composición temporal de muchas escenas Sentinel-2 de un catálogo STAC | FloRast |
| Procesar áreas grandes en un equipo con poca RAM sin partir el trabajo a mano | FloRast |
| Correr un proceso pesado desde la consola o un complemento de QGIS sin arriesgar la sesión | FloRast (modo aislado) |
| Estadísticas por polígono sobre un ráster grande, con memoria acotada | FloRast |
| Mediana o mayoría por polígono, o polígonos en formatos distintos de GeoJSON fuera de QGIS | GDAL / QGIS |
| Un entorno donde no se puede o no se quiere instalar GDAL | FloRast |
| La herramienta más probada y estable del ecosistema | GDAL |

Las dos se complementan: la salida de FloRast es un COG normal, que GDAL y QGIS abren como
cualquier otro ráster.

## 9. Lo que todavía no hace

- Una sola fuente de datos probada: Sentinel-2 L2A de Earth Search (`sentinel-2-c1-l2a`).
- Dos algoritmos en QGIS (composición temporal y estadísticas zonales). Faltan el índice sobre
  capas locales, el mosaico y LiDAR, que por ahora se usan desde Python.
- Polígonos solo en GeoJSON; sin mediana ni percentiles por polígono.
- Ortomosaicos: no lee GeoTIFF con las bandas guardadas por separado ni aplica máscaras internas (avisa);
  el mosaico no iguala colores; JPEG da diferencias de redondeo con GDAL
  (≤ 4 de 255, 92,5 % idéntico).
- Si una tesela no se puede leer después de todos los reintentos, el trabajo falla con un error
  claro en vez de omitir esa escena.
- Con límites de memoria muy chicos es más lento a propósito: en la región mediana, con 256 MiB,
  tardó 21 min, contra 148 s de odc-stac sin límite de memoria. Con más memoria descarga menos y
  termina antes (64 s en vez de 117 s en la zona de prueba).
- Solo Windows de 64 bits.

## 10. Para saber más

- `README.es.md`: instalación y primer uso.
- `docs/FloRast_guia_de_uso.pdf` (texto en `docs/GUIA_DE_USO.md`): guía de uso de la librería de Python, con todos los comandos.
- `docs/DESIGN.md`: diseño y registro de decisiones de cada fase.
- `docs/STABILITY.md`: pruebas de estabilidad con resultados medidos.
- `docs/BENCHMARKS.md`: mediciones de rendimiento.
