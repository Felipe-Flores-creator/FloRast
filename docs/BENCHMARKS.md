# FloRast — Benchmarks: resultados medidos

Solo resultados medidos, con fecha, equipo, datos y comando para reproducirlos. Las
comparaciones formales de velocidad contra `gdalwarp`, rioxarray + dask y odc-stac son de la
Fase 6; en la Fase 4 solo hay mediciones informativas.

Equipo: Windows 11, Intel i5-1240P (**CPU híbrida: 4 núcleos P con HT + 8 núcleos E = 16 hilos
lógicos**), 7,7 GB de RAM, SSD de portátil, rustc 1.100.1 (MSVC), perfil `release`. Un portátil:
la temperatura y la energía hacen variar los tiempos; por eso se informa la mediana de 3 corridas
con su mínimo y máximo.

## Lecturas repetidas y región grande — 2026-12-15

Informativo, una corrida cada uno, con red real (Earth Search). Comando:
`cargo run --release -p florast-bench --bin emblematic -- <salida.tif> <MiB> <oeste> <sur> <este> <norte> --cache <fracción> --order rows|strips`.
"Veces por tesela" = teselas leídas / teselas distintas (contadores nuevos de la caché,
`Engine.cache_stats` en Python): 1,0 significa que ninguna tesela se descargó dos veces.

### Zona de prueba (−71,80, −34,60, −71,575, −34,508): 2094×1077 px, 46 escenas, 20 días

| Corrida | Memoria | Caché | Orden de bloques | Leído | Tiempo | Veces por tesela |
|---|---|---|---|---|---|---|
| A (como antes) | 512 MiB | 25 % | fila por fila | 2 513 MiB | 117 s | 4,04 |
| B | 512 MiB | 25 % | por franjas | 2 349 MiB | 114 s | 3,76 |
| C | 512 MiB | 50 % | por franjas | 1 634 MiB | 94 s | 2,26 |
| D | 1 GiB | 50 % | por franjas | 633 MiB | 64 s | **1,02** |
| E | 1 GiB | 50 % | fila por fila | 654 MiB | 63 s | 1,04 |

Las cinco salidas son **idénticas píxel a píxel**. Lo que decide es cuántas teselas caben en la
caché: con 1 GiB y la mitad para caché, cada tesela se descarga una vez. En esta zona (3 filas de
bloques) el orden por franjas casi no cambia nada; ayuda cuando la región es ancha, porque el
orden fila por fila necesita guardar las teselas de una fila completa de bloques.

### Mitad oeste de O'Higgins (−72,1, −34,9, −71,1, −33,95): la prueba grande

| | |
|---|---|
| Grilla | 9463×10776 px a 10 m (**102 Mpx**), EPSG:32719, cruza las zonas UTM 18 y 19 |
| Datos | 146 escenas Sentinel-2 L2A, 20 días con datos (2025-12-01 → 2026-02-28) |
| Memoria | límite 1 GiB (caché 50 %); pico reservado 1 024 MiB; **pico real del heap 911 MiB** |
| Tiempo | **38,5 min** (2 312 s) |
| Leído | 37,4 GiB en 36 106 pedidos (≈ 16 MiB/s); 2,83 lecturas por tesela |
| Salida | COG Float32 de 355 MB; 418 bloques |
| Verificación | la subregión de diagnóstico (566×461 px, ya comparada contra GDAL + NumPy) recortada de esta salida: máscara idéntica, 99,998 % de píxeles idénticos (5 difieren en ≤ 1,4·10⁻⁴ de NDVI) |

Con regiones grandes, cada bloque usa más escenas (teselas MGRS que se solapan) y 512 MiB de caché
no alcanzan para que ninguna tesela se repita: 2,83 lecturas por tesela. El 97 % del tiempo de los
bloques fue espera de memoria: con más memoria iría más rápido (no se probó más de 1 GiB: el equipo
tenía 2 GiB libres).

## Ortomosaico de dron (JPEG) — 2026-12-15

Ortomosaico público de OpenAerialMap: "FAZENDA_CANAVIAL_UBERABA_2026_09_09" (GJS Consultoria e
Projetos, CC-BY 4.0; DJI FC3170), 15308×6461 px RGB a 9,4 cm, EPSG:31982, COG con JPEG YCbCr
(calidad 75), 24 MB. 105 parcelas de 100×100 m. Una corrida, archivo local en la caché del sistema.

| | FloRast (`zonal_stats`, 3 bandas) | GDAL 3.9.2 + NumPy |
|---|---|---|
| Tiempo | 1,4 s | 8,4 s |
| Memoria | límite 128 MiB (pico reservado 128 MiB) | arreglos completos: ≈ 1 GiB |
| Conteo por parcela | idéntico en las 105 | — |
| Media por parcela | diferencia máx. 0,14 (de 0–255), 0,24 % relativa | — |

La diferencia viene solo de descomprimir JPEG (ver `STABILITY.md`).

## Fase 4 — 2026-12-13

Informativo, una corrida cada uno; los tiempos dependen de la red (5–15 MiB/s en estas corridas).
Comando: `cargo run --release -p florast-bench --bin emblematic -- <salida.tif> 256 <oeste> <sur> <este> <norte> [--tile N]`.

### Caso emblemático (mediana de NDVI con máscara SCL, verano, 256 MiB)

| Región | Píxeles | Escenas | Leído | Tiempo | Pico real del heap |
|---|---|---|---|---|---|
| Pequeña (−72,04, −34,52, −71,96, −34,46) | 756×689 | 46 | 377 MiB (538 pedidos) | 77 s | 139 MiB |
| Mediana (−72,15, −34,65, −71,85, −34,35) | 2856×3411 | 92 | 11,3 GiB (8 347 pedidos) | 21 min (1 188 s de espera de memoria) | 217,5 MiB |

Referencia informativa: odc-stac 0.5.3 cargó la región mediana en 148 s, sin límite de memoria. No es una comparación justa (límites distintos); la formal es de la Fase 6.

### Cómo llegó ahí la región pequeña (misma red, mismo día)

| Versión | Leído | Tiempo | Nota |
|---|---|---|---|
| `Stack` con los planes de los miembros hechos en el coordinador | 915 MiB | 200 s | dos bloques leían la misma tesela |
| Miembros replanificados justo antes de cargarlos | 702 MiB | 76 s | |
| + posiciones del warp por fila y costo del mosaico corregido | 389 MiB | 36 s | un solo bloque (sin duplicación) lee 377 MiB: queda 3 % de duplicación |
| + mosaicos diarios leídos escena por escena | 377 MiB | 77 s | menos lecturas simultáneas con solo 4 bloques. Es el precio de que la región mediana quepa en 256 MiB (antes: un bloque de 292 MiB) |

### Reproyección (una escena, grilla de 2048², 256 MiB, red)

- 11,5 MiB leídos por remuestreo. Entre 2 y 48 s según la red ese momento; el cálculo es despreciable.
- `proj-core`: 0,43 µs/punto UTM → UTM; la malla calcula unas 300 transformaciones exactas por bloque de 512².

## Fase 3 — 2026-12-13

### Fusión: grafo frente a la función NDVI de la Fase 1

Mismos datos y equipo que la curva de speedup (escena completa local, salida Deflate, presupuesto
1 GiB). La función de la Fase 1 copia ambas bandas a arreglos `f64` del tamaño del bloque; el grafo
evalúa `(nir − rojo) / (nir + rojo)` fila por fila. Mediana de 3 corridas alternadas.

Comando: `cargo run --release -p florast-bench --bin fusion -- B04.tif B08.tif salida.tif 1024 512 3 <hilos>`

| Hilos | Modo | Total (s) | Mapeo (s·hilo) | Pico reservado (MiB) | Pico de heap (MiB) |
|---|---|---|---|---|---|
| 1 | Fase 1 (`f64`) | 28,20 | 1,23 | 298,9 | 263,8 |
| 1 | Grafo fusionado | 28,02 | 1,23 | 296,9 | 261,1 |
| 8 | Fase 1 (`f64`) | 6,02 | 1,68 | 405,1 | 296,5 |
| 8 | Grafo fusionado | 6,63 | 1,68 | 393,2 | 292,8 |

**Lectura:** sin diferencia medible en tiempo; 2–12 MiB menos de memoria reservada. La diferencia
de tiempo total con 8 hilos (6,0 frente a 6,6 s) está dentro de la variación entre corridas de
este portátil (ver la curva de speedup). El NDVI de la Fase 1 ya era un solo recorrido, así que no
había intermedios que eliminar: la fusión permite escribir **cualquier** expresión (EVI, máscaras,
reducciones) con el rendimiento de un kernel escrito a mano.

### Operaciones sobre datos remotos (informativo, una corrida)

`ops_ref` sobre HTTPS desde Chile, ventana de 2048² (4 194 304 px), límite automático de memoria:

| Operación | Tiempo | Leído | Pico reservado |
|---|---|---|---|
| NDVI (primera corrida de la sesión) | 11,9 s | 12,0 MiB | 132 MiB |
| NDWI | 4,8 s | 11,7 MiB | 132 MiB |
| NBR (B12 de 20 m ampliada) | 2,3 s | 7,6 MiB | 116 MiB |
| EVI (3 bandas) | 4,2 s | 17,5 MiB | 153 MiB |
| Compuesto de 7 escenas (21 fuentes), límite automático (600 MiB) | 31,9 s | 69,1 MiB | 600 MiB (espera de memoria 9,9 s) |
| El mismo compuesto con 128 MiB | 84,4 s | 131,9 MiB | 127 MiB (un bloque a la vez; espera 78 s) |
| El mismo compuesto con 64 MiB | error claro antes de leer: el bloque cuesta 107 MiB | — | — |

El costo de memoria de las reducciones temporales crece con el número de escenas: deuda técnica
para la Fase 4 (`DESIGN.md` §10 quinquies).

## Fase 2 — 2026-12-13

### Curva de speedup: NDVI de una escena Sentinel-2 completa

Datos: `B04.tif` y `B08.tif` de `S2A_T19HBB_20260226T145224_L2A` (Earth Search,
`sentinel-2-c1-l2a`), descargados a disco local para aislar la red: 10980×10980 `u16`, teselas de
1024, DEFLATE + predictor (217 + 224 MiB con overviews). Salida: NDVI `f32` en COG con teselas de
512 (desalineadas respecto de las de origen), Deflate nivel 6. Presupuesto: 1 GiB (la caché de
256 MiB alcanza para una fila de teselas de origen, así que cada tesela se lee una vez: 328,8 MiB
leídos en todas las corridas).

Comando:
`cargo run --release -p florast-bench --bin speedup -- B04.tif B08.tif salida.tif 1024 512 3 1,2,4,6,8,10,12,15`

| Hilos | Mediana (s) | Mín–máx (s) | Speedup | Eficiencia | Pico reservado (MiB) |
|---|---|---|---|---|---|
| 1 | 28,03 | 27,42–29,95 | 1,00 | 1,00 | 298 |
| 2 | 17,54 | 17,49–18,82 | 1,60 | 0,80 | 299 |
| 4 | 11,80 | 11,77–12,88 | 2,38 | 0,59 | 333 |
| 6 | 9,23 | 8,79–9,57 | 3,04 | 0,51 | 370 |
| 8 | 7,30 | 7,27–7,50 | 3,84 | 0,48 | 408 |
| 10 | 8,32 | 6,96–8,45 | 3,37 | 0,34 | 442 |
| 12 | 6,60 | 5,92–7,19 | 4,25 | 0,35 | 472 |
| 15 | 6,50 | 5,53–6,75 | **4,31** | 0,29 | 484 |

Con 1 a 8 hilos la escala es buena (×3,84 con 8). De 8 a 15 casi no mejora: con más de 8 hilos
entran los núcleos E y los segundos hilos HT de los núcleos P, que rinden bastante menos. El punto
de 10 hilos varía entre corridas (otra serie de la misma sesión dio 6,76 s); se informa tal cual.
El mejor tiempo individual fue 5,53 s (×5,1 sobre la mediana de 1 hilo). Los bytes leídos son
328,8 MiB en todas las corridas: más hilos no producen más lecturas.

### Dónde se va el tiempo

`JobOutput::stages` acumula el tiempo por etapa (suma sobre todos los hilos). Con 1 hilo
(corrida de diagnóstico, mismos datos):

| Etapa | Segundos | % |
|---|---|---|
| Codificación de la salida (Deflate nivel 6 de `f32`, `miniz_oxide`) | 22,6 | **76 %** |
| Función NDVI (incluye copiar ambas bandas a `f64`) | 1,4 | 5 % |
| Copia de teselas a bloques | 0,7 | 2 % |
| Escritura | 0,3 | 1 % |
| Lectura y descompresión de las teselas de origen (el resto) | ≈ 5 | ≈ 16 % |

Sin compresión de salida (`speedup … none`) un hilo tarda 8,6–9,5 s, pero desde 4 hilos el tiempo
se estanca en ≈ 5,5 s: el límite pasa a ser **escribir 460 MiB sin comprimir al disco** (4,5–4,9 s
de escritura medidos en el hilo coordinador). Con Deflate la salida pesa menos y la escritura toma
0,3–0,4 s.

**Lectura:** NDVI con salida comprimida está dominado por la compresión. La escala está limitada
por la CPU híbrida (los núcleos E y los hilos HT rinden bastante menos que un núcleo P; el tiempo
de CPU sumado de la codificación pasa de 22 s con 1 hilo a 44 s con 15). Mejoras con datos para la
Fase 6: predictor 3 para flotantes, backend `zlib-rs` de `flate2`, nivel por defecto.

### Lecturas con grillas desalineadas: caché y cargas compartidas

Sintético 4608² `u16` (2 bandas, 55,8 MiB en disco), NDVI, 15 hilos. "Leídos" = bytes pedidos al
almacenamiento por el trabajo.

| Origen / salida | Presupuesto | Antes (caché sin cargas compartidas) | Después (cargas compartidas) |
|---|---|---|---|
| 1024 / 256 | 16 MiB | 736,1 MiB (13,2×) | 210,8 MiB (3,8×) |
| 1024 / 256 | 64 MiB | — | 210,8 MiB (3,8×) |
| 1024 / 256 | 512 MiB | 371,3 MiB (6,7×) | **55,9 MiB (1,0×)** |
| 1024 / 512 | 64 MiB | 198,4 MiB (3,6×) | 105,4 MiB (1,9×) |
| 256 / 256 (alineado) | 4 MiB | 55,9 MiB | 55,9 MiB |

Con presupuestos chicos, la caché (25 % del presupuesto) no alcanza para una fila de teselas de
origen y hay relecturas; ver la deuda técnica en `DESIGN.md` §10 quater. Ajuste medido: si el
coordinador vacía la caché solo cuando no hay bloques en vuelo (y no mientras espera a que
terminen), el caso 1024/256 con 16 MiB baja de 300,3 a 210,8 MiB leídos.

### ¿Pool de buffers?

`cargo run --release -p florast-bench --bin allocbench -- <lado> <iteraciones> <hilos>`: reservar,
llenar y soltar un buffer `f64` nuevo frente a reutilizar uno.

| Buffer | Hilos | Nuevo | Reutilizado | Diferencia por buffer |
|---|---|---|---|---|
| 512² (2 MiB) | 1 | 572,5 µs | 195,9 µs | +376,7 µs |
| 1024² (8 MiB) | 1 | 2299,3 µs | 959,2 µs | +1340,0 µs |
| 512² (2 MiB) | 15 | 251,0 µs | 274,8 µs | −23,8 µs |
| 1024² (8 MiB) | 15 | 1202,2 µs | 1457,3 µs | −255,1 µs |

Con 1 hilo un buffer nuevo cuesta más (fallos de página al tocarlo por primera vez); con 15 hilos
no hay diferencia (manda el ancho de banda de memoria). En NDVI (≈ 9 MiB de buffers por bloque de
512, 484 bloques) eso es ≈ 0,8 s de 23–30 s con 1 hilo (< 3 %) y ≈ 0 con 15. **Decisión: no
implementar un pool por ahora** (`DESIGN.md` §10 quater).
