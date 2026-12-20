# FloRast — Estabilidad: resultados medidos

Este documento registra **solo resultados medidos**, con fecha, equipo y comando para
reproducirlos. Lo que todavía no se mide aparece como pendiente, sin cifras.

Equipo: Windows 11, Intel i5-1240P (16 hilos lógicos), 7,7 GB de RAM, rustc 1.100.1
(MSVC), perfil `release`.

## Fase 1 — 2026-12-12

Comando: `cargo test --release --workspace -- --nocapture`. Resultado: **25/25 pruebas pasan.**

### Cancelación

| Prueba | Qué hace | Resultado |
|---|---|---|
| `florast-core/tests/engine.rs::cancellation_latency_under_one_second_hundreds_of_times` | 200 corridas; cancela en instantes pseudoaleatorios (semilla fija) durante lecturas lentas (0–40 ms), kernels largos (0,5–2 ms por fila, consultando el token) o ambos | Peor latencia **2,4–3,1 ms** en tres ejecuciones (criterio: < 1 s). En todas las cancelaciones, la salida parcial se descartó |
| `…::cancellation_aborts_hung_network_reads` | Lectura que nunca termina (red colgada) | Se cancela en < 1 s; la salida se descarta |
| `…::dropping_the_handle_cancels_the_job` | Soltar el `JobHandle` sin esperar | El trabajo se detiene |
| `florast-io/tests/cog.rs::cancel_never_leaves_partial_or_temporary_files` | 60 corridas con el escritor COG real; cancela en instantes pseudoaleatorios | 60/60 cancelaciones efectivas; peor latencia **3,2–4,6 ms**; **0 archivos parciales y 0 temporales** en el directorio |
| `…::existing_output_is_replaced_only_on_success` | Destino existente + trabajo cancelado | El archivo anterior queda intacto; solo se reemplaza al terminar con éxito |

### Errores y panics

| Prueba | Resultado |
|---|---|
| Error de lectura en un bloque | Error tipado `Network` con el mensaje de origen; salida descartada |
| Panic en lectura y en kernel | `Internal { "panic: …" }`; el motor sigue funcionando después |
| Callback de progreso que hace panic | El trabajo termina bien; el callback se desactiva |
| Archivo inexistente / no TIFF / truncado | `NotFound` / `CorruptFile` / `CorruptFile("archivo truncado: se esperaban 4226 bytes y llegaron 3567")` |
| Directorio de salida inexistente | `Io` **antes** de procesar |
| Servidor HTTP sin lecturas parciales (Range) | `Unsupported` con sugerencia (verificado a mano con `python -m http.server`) |
| Puerto cerrado | `Network` tras los reintentos configurados (1 reintento: 4,2 s; 4 reintentos por defecto: ≈ 11 s) |

### Fuzzing de humo (mutación de bytes)

`florast-io/tests/cog.rs::mutated_files_never_panic`: muta de 1 a 8 bytes al azar (y
trunca 1 de cada 5) de un COG válido; luego lo abre y lee.

- **Antes de las correcciones**, este test encontró: (1) una **asignación de 63.887.638.560 bytes
  que abortaba el proceso** (`async-tiff`, `read_tag_value`: `Vec::with_capacity(count)` con un
  conteo corrupto de la cabecera), y (2) tres panics en `async-tiff` (`ifd.rs:388`,
  `ifd.rs:802`, `metadata/reader.rs:275`). Correcciones: ver `vendor/README.md` y `florast-io/src/guard.rs`.
- **Después:** 6 semillas × 3.000 mutaciones (`FLORAST_FUZZ_ITERS=3000 FLORAST_FUZZ_SEED=n`) =
  **18.000 archivos, 0 abortos, 0 panics que escapen**. Entre 52 y 84 por semilla se leyeron
  bien (la mutación no tocó datos críticos); el resto terminó con error claro.
- Limitación: es fuzzing por mutación, no guiado por cobertura. `cargo fuzz` (requiere
  nightly y en la práctica Linux) queda para la CI.

## Fase 2 — 2026-12-13

Comando: `cargo test --workspace`. Resultado: **47/47 pruebas pasan** (incluye 1 prueba de
propiedades con 48 casos). Además: `cargo clippy --workspace --all-targets -- -D warnings`
sin avisos (salvo el aviso conocido de `async-tiff`).

### Memoria (prueba 7)

Se mide el **heap real** con un asignador global instrumentado (`tools/florast-bench/src/alloc.rs`)
que cuenta bytes vivos y pico. "Heap +" = pico durante el trabajo − heap antes de lanzarlo
(fuentes abiertas, escritor creado). Datos = entradas sin comprimir + salida sin comprimir.

| Corrida | Datos / presupuesto | Presupuesto | Heap + | Pico reservado |
|---|---|---|---|---|
| Sintético 4608², origen 256, salida 256 (`memtest`) | **40,5×** | 4 MiB | 1,8 MiB | 2,4 MiB |
| Sintético 4608², origen 1024, salida 256 | 10,1× | 16 MiB | 11,4 MiB | 16,0 MiB |
| Sintético 4608², origen 1024, salida 512 | 6,8× | 24 MiB | 14,1 MiB | 23,6 MiB |
| Sintético 4608², origen 512, salida 512 | 13,5× | 12 MiB | 7,0 MiB | 8,7 MiB |
| CI: `tools/florast-bench/tests/memory.rs` (3584², 1 y 8 hilos) | **24,5×** | 4 MiB | 1,8 MiB | 2,4 MiB |
| **Escena real completa por HTTPS** (`memtest_url`, B04+B08 de `S2A_T19HBB_20260226T145224_L2A`, 10980², salida 512) | **28,7×** | 32 MiB | 12,7 MiB | 31,9 MiB |

- En **ninguna** corrida el heap superó el presupuesto, ni siquiera contando la memoria que el motor
  no controla (tokio, hyper/reqwest/rustls, metadatos). Los costos del plan son cotas superiores.
  Margen documentado: **4 MiB** (lo que usa la prueba de CI; el excedente medido fue 0).
- Reproducir: `cargo run --release -p florast-bench --bin memtest -- <dir> 4608 256 256 4` y
  `cargo run --release -p florast-bench --bin memtest_url -- <rojo> <nir> <salida> 32 512 0 0 10980 10980`.

### Límite estricto de memoria (equivalente de cgroup en Windows)

`tests/reference/job_limit.py` ejecuta `memtest` dentro de un **Job Object** con
`JOB_OBJECT_LIMIT_PROCESS_MEMORY` (memoria comprometida del proceso). Si el proceso lo superara,
sus reservas fallarían. Datos: sintético 8192² (512 MiB de datos), presupuesto 16 MiB (32×).

| Límite del job | Resultado | Pico de memoria comprometida |
|---|---|---|
| 48 MiB | termina bien | 15,2 MiB |
| 20 MiB | termina bien | 15,4 MiB |
| 10 MiB (menor que el propio presupuesto: mal configurado) | **no se cae**: error claro `memoria insuficiente para un bloque de 1×512×512 (1048576 bytes): el sistema no pudo reservarlos`, código de salida 1 | 9,8 MiB |

**No se probará en Linux** (decisión del usuario, 2026-12-13): la prueba con cgroup queda sin
hacer y la de Job Object es la evidencia de este criterio. `MemoryLimit::Auto` lee el cgroup con
`sysinfo`, pero ese camino no está verificado en un Linux real.

### Cancelación y fugas (prueba 6)

| Prueba | Resultado |
|---|---|
| `florast-core/tests/engine.rs::cancellation_latency_under_one_second_hundreds_of_times` (200 corridas) | sigue pasando con el presupuesto |
| `…::budget_is_shared_between_jobs_and_waiting_job_cancels_fast`: un trabajo esperando memoria que otro retiene | se cancela en < 1 s; no avanzó mientras esperaba |
| `florast-io/tests/leaks.rs`: 300 cancelaciones con lectura COG local, caché y escritor COG reales | 300/300 efectivas; **handles del proceso: 138 antes, 139 después** (una fuga de un handle por corrida daría +300); 0 bytes reservados tras vaciar la caché; 0 temporales |
| `florast-io/tests/faults.rs`: cancelar con una respuesta HTTP colgada a mitad del cuerpo | **0,7–1,1 ms** |

### Inyección de fallos (prueba 8)

Servidor HTTP/1.1 de pruebas (`florast-io/tests/common/http.rs`) que corta o cuelga las
respuestas de los rangos de teselas.

| Fallo | Resultado |
|---|---|
| Respuesta truncada (corte persistente) | Reintentos con backoff y luego error `Network` con la URL, en ≈ 120 ms con `max_retries = 1` |
| Respuesta truncada transitoria (3 cortes) | **Se recupera**: el trabajo termina y el resultado es correcto (3 reintentos) |
| Respuesta colgada a mitad del cuerpo | Error `Network` al vencer `request_timeout` (2,0 s configurados) |
| Tesela corrupta que esperan 64 bloques a la vez | Todos reciben `CorruptFile`; sin salida parcial; la carga fallida no se reutiliza en el trabajo siguiente; 0 bytes reservados |
| Destino de solo lectura (Windows) | `Io` con la ruta: "no se pudo reemplazar el destino (¿está abierto en otra aplicación?): Acceso denegado"; el archivo original queda intacto, sin temporales |
| Disco lleno durante la escritura (inyectado en el destino) | `Io` (`StorageFull`); salida descartada; 0 bytes reservados |
| Bloque mayor que el presupuesto | `OutOfMemory` antes de procesar, con la sugerencia de aumentar el límite o reducir el bloque |

## Fase 3 — 2026-12-13

Comando: `cargo test --workspace`. Resultado: **59/59 pruebas pasan**. `clippy -D warnings` sin
avisos (salvo el conocido de `async-tiff`).

| Prueba | Resultado |
|---|---|
| `florast-core/tests/graph.rs::any_grid_and_threads_give_reference_result` (proptest, 32 casos: ráster 1–47 × 1–39, bloque 1–49, 1–4 hilos, 10 % todo sin dato; focales anidados con halo 3 y reducción) | idéntico a la evaluación directa. Con el halo desactivado a propósito, la prueba falla (verificado) |
| Semántica (división por cero, NaN, comparaciones, `select`, `is_in`, escala/desplazamiento, salida entera) | idéntica a la evaluación directa con bloques de 1×1 a 64×64 |
| Costo de memoria de los focales | con un presupuesto de 256 KiB el resultado es correcto y el pico no lo supera; un bloque que no cabe da `OutOfMemory` antes de procesar |
| `florast-ops/tests/ops.rs::cancel_inside_heavy_focal_is_fast_and_releases_memory` (media móvil de radio 20 sobre bloques de 1024², cancelación a 50, 300 y 900 ms) | peor latencia **7 ms**; 0 bytes reservados después |
| Comparación con NumPy/GDAL sobre datos reales (`tests/reference/compare_ops.py`) | ver `DESIGN.md` §10 quinquies: idéntico bit a bit salvo pendiente y orientación (diferencia de precisión de `gdaldem`, explicada) |

## Fase 4 — 2026-12-13

Comando: `cargo test --workspace`. Resultado: **69/69 pruebas pasan**. `clippy -D warnings` sin
avisos (salvo el conocido de `async-tiff`).

| Prueba | Resultado |
|---|---|
| `florast-warp/tests/warp.rs::warp_and_mosaic_are_block_and_thread_invariant` (proptest, 24 casos: bloques 1–299 × 1–299, 1–4 hilos, los 3 remuestreos, warp UTM 18S → 19S solo o en mosaico con una fuente 19S, con franjas sin dato) | idéntico con cualquier bloque e hilos, sin lecturas fuera de la ventana planificada. **Detectó un error real**: la malla anclada al bloque hacía depender el vecino más cercano del tamaño de bloque (corregido) |
| `warp.rs` (unitaria): error de la malla frente a la transformación exacta en cada píxel de 4 bloques (incluidos 1 fila y 33×7) | ≤ 0,125 px; la posición de un píxel es la misma desde cualquier bloque |
| Identidades: warp a la misma grilla = copia exacta (3 remuestreos); factor 2 con vecino = `Upsample`; fuente fuera de la grilla = todo sin dato y sin lecturas | exactas |
| `florast-core/tests/graph.rs::stack_streams_members_and_fits_where_parallel_loads_do_not`: 20 escenas simuladas con carga y decodificado de 2 MiB cada una, mediana, presupuesto 12 MiB | en paralelo: `OutOfMemory` claro antes de empezar; con `Stack`: resultado idéntico a la referencia con 3 tamaños de bloque e hilos, pico ≤ presupuesto, **nunca más de una carga por bloque en vuelo** (contado) |
| `cancel_during_sequential_reads_is_fast_and_releases_memory`: 30 miembros de 40 ms cada uno, cancelación a 100, 300 y 700 ms | peor latencia **0,7 ms**; 0 bytes reservados después |
| Espera de memoria entre miembros | acotada a 30 s, termina en `OutOfMemory` con contexto (no se observó en ninguna corrida) |
| Red: una lectura que falló después de los reintentos durante las comparaciones | error claro con la URL ("la lectura falló después de los reintentos configurados…"); el trabajo terminó sin salida parcial |
| Caso emblemático, subregión pequeña, 256 MiB | pico real del heap 139 MiB (asignador instrumentado) |
| Caso emblemático, subregión mediana (9,7 Mpx, 92 escenas × 3 bandas, 11,3 GiB leídos por HTTPS, 21 min), 256 MiB | pico real del heap **217,5 MiB**; terminó sin errores |

## Fase 5 — 2026-12-14

Entorno adicional: QGIS 4.4.0 (Qt 6.11.1, PyQt 6.12.0, Python 3.12 de QGIS) en Windows 11; wheel
`florast-0.0.1-cp310-abi3-win_amd64.whl` instalada en una carpeta aparte con `pip --target` (sin
tocar la instalación de QGIS). Las pruebas con trabajo real leen Sentinel-2 de Earth Search por
HTTPS.

Comandos:

- `.\tests\reference\qgis-python.ps1 crates\florast-py\tests\test_api.py <carpeta>` (API, errores, cancelación, GIL)
- `.\tests\reference\qgis-python.ps1 crates\florast-py\tests\test_isolated.py <carpeta>` (modo aislado)
- `.\tests\reference\qgis-python.ps1 crates\florast-py\tests\emblematic.py <carpeta> <salida> 256 -72.04 -34.42 -71.98 -34.38 <referencia>`
- `.\qgis\tests\run.ps1 <carpeta> <capa.tif> responsiveness|cancel|duration` (dentro de QGIS)

### Caso emblemático desde Python (criterio pendiente de la Fase 4)

| Qué | Resultado |
|---|---|
| `florast.composite(...)` con `Engine(memory_mib=256)`, región de diagnóstico (566×461 px, 92 ítems, 20 días, 4 tiles MGRS, dos zonas UTM), progreso por sondeo `wait(0.1)` | la llamada vuelve en **0,1 ms**; terminó en 195,6 s (498 MiB leídos en 827 pedidos); **pico reservado 154,5 MiB ≤ 256 MiB** |
| Comparación con la salida del binario `emblematic` (ya comparada contra GDAL + NumPy y odc-stac, Fase 4) | **idéntica píxel a píxel** |
| El binario `emblematic` reescrito sobre `florast_stac::composite` | salida **idéntica byte a byte** a la de la Fase 4 |

### GIL (prueba 5)

| Prueba | Resultado |
|---|---|
| `test_api.py::Gil`: un hilo de Python intenta despertar cada 5 ms durante 25 s mientras el motor busca, abre ~800 COG y procesa bloques, y el hilo principal espera en `job.wait(0.2)`; con callback de progreso activo | 4 623 despertares; atraso **p99 1,0 ms, máx. 4,0 ms** (criterio de la prueba: p99 < 20 ms, máx. < 100 ms) |

### Cancelación desde Python (prueba 6, parte con red real)

| Prueba | Resultado |
|---|---|
| `test_api.py::Cancellation`: 12 cancelaciones en instantes al azar; la mitad espera a la etapa de bloques | etapas alcanzadas: búsqueda STAC, apertura de escenas y procesando bloques; **peor latencia 14 ms**; sin salida ni temporales; memoria reservada después = solo teselas terminadas de la caché; **0 tras vaciarla** |
| Defecto encontrado y corregido | tras cancelar durante los bloques quedaban **12,7 MiB** reservados por cargas de teselas a medio hacer que la caché guardaba y nadie volvería a sondear (no crecía sin límite: se liberaban al desalojarse o vaciar la caché). Ahora el motor las quita de la caché cuando un trabajo termina con error o cancelación (`TileCache::drop_unfinished`); `leaks.rs` verifica además que, antes de vaciar la caché, lo reservado sea igual a lo que hay en ella |

### Modo aislado (prueba 9)

| Prueba (`test_isolated.py`) | Resultado |
|---|---|
| Terminación forzada del trabajador mientras procesa bloques | el llamador sigue vivo; `WorkerError` en **10 ms** ("el proceso trabajador de FloRast fue terminado (código de salida 1) sin entregar un resultado. El proceso principal sigue funcionando."); **sin archivos** en la carpeta de salida (el padre borra el temporal del trabajador por su pid) |
| Fallo nativo del trabajador (`abort`) | `WorkerError` con código 0xC0000409; el llamador sigue vivo |
| Cancelación por el protocolo | **18 ms**; el trabajador termina solo con código 2 (sin terminación forzada) |
| El padre cierra stdin (como si QGIS muriera) | el trabajador cancela y termina solo (código 2) |
| Pedido no válido | `InvalidInputError`, código 3 |
| Costo de arranque del proceso trabajador | **2,7–4,4 ms** (`Popen` hasta tener el pid); el ejecutable pesa 10,4 MiB |

### Dentro de QGIS (pruebas 4, 6 y 10)

`qgis/tests/test_qgis.py` abre una `QgsApplication` con interfaz, un `QgsMapCanvas` visible con una
capa ráster y un botón, registra el proveedor del complemento y ejecuta `florast:composite` como
`QgsProcessingAlgRunnerTask` en el administrador de tareas de QGIS. Región de 0,04° × 0,03° que
cruza el límite de zonas UTM (12 escenas de enero de 2026, T18HYG y T19HBB).

| Prueba | Modo | Resultado |
|---|---|---|
| **4. Respuesta de la interfaz**: temporizador de 10 ms que mide el atraso del bucle de eventos; cada 100 ms, por turnos, acercar/alejar, desplazar el mapa, clic simulado en el botón y movimiento del ratón sobre el lienzo | línea base (10 s, sin trabajo) | p99 3,2 ms; máx. 10,6 ms |
| | aislado (32,1 s de trabajo, 3 205 muestras, 64 clics) | **p99 3,4 ms; máx. 5,3 ms; 0 bloqueos > 100 ms** |
| | en proceso (30,4 s, 3 040 muestras, 111 clics) | **p99 3,1 ms; máx. 7,4 ms; 0 bloqueos > 100 ms** |
| **6. Cancelación desde Processing** (`feedback.cancel()` 0,5 s después de entrar a la etapa de bloques) | aislado | tarea terminada en **60 ms**; sin archivos |
| | en proceso | **37 ms**; sin archivos |
| **9. Matar el trabajador dentro de QGIS** (`taskkill /F` 0,5 s después de entrar a la etapa de bloques) | aislado | la tarea falla con "el proceso trabajador de FloRast terminó inesperadamente (código de salida 1) sin entregar un resultado. El proceso principal sigue funcionando."; **sin archivos**; interfaz p99 12 ms, máx. 13 ms; **el algoritmo vuelve a funcionar** después (24,4 s) |
| **5. GIL dentro de QGIS** | en proceso | cubierta por la prueba 4: el motor corre dentro del proceso de QGIS, llamado desde el hilo de Processing, y el bucle de eventos (hilo principal de Python) no se atrasa |

**10. Ejecuciones repetidas** (`duration --runs 6`): el algoritmo corre 6 veces seguidas por modo en
la misma sesión de QGIS (región de una sola tesela, 6 escenas, motor de 256 MiB); tras cada corrida
se mide la memoria privada del proceso de QGIS (`GetProcessMemoryInfo`).

| Modo | Memoria privada de QGIS tras cada corrida (MiB) | Resultado |
|---|---|---|
| aislado | 671,8 · 671,7 · 671,7 · 671,6 · 671,6 · 671,6 | **sin crecimiento** (−0,2 MiB) |
| en proceso | 679,2 · 682,1 · 681,5 · 682,4 · 686,0 · 683,8 | sin crecimiento sostenido: oscila en 679–686 (+1,7 MiB de la 2.ª a la 6.ª) |
| en proceso (serie anterior, misma prueba) | 677,4 · 678,0 · 677,3 · 675,7 · 677,9 · 677,5 | plana |

Las 12 corridas terminaron bien (21–119 s cada una, según la red). Una serie anterior tuvo 1 de 12
corridas fallidas por un corte de red de S3; con eso se amplió la ventana de reintentos (abajo).
El modo aislado no suma memoria a QGIS: la memoria del motor vive y muere con el proceso
trabajador.

Observación de red durante estas pruebas: el equipo entra en espera moderna por inactividad, lo que
corta la red. Las corridas afectadas terminaron con `NetworkError` claro (nunca colgadas). Las
pruebas largas ahora piden a Windows no entrar en espera mientras corren
(`SetThreadExecutionState`, solo para ese proceso). Además, sin espera de por medio, 3 de unas 30
corridas reales fallaron por un corte del cuerpo de la respuesta de S3 que duró más que la ventana
de reintentos (4 reintentos desde 0,1 s: 1,5 s). La ventana se amplió a unos 13 s (6 reintentos
desde 0,25 s, hasta 5 s cada uno). La búsqueda STAC no tenía reintentos y ahora los tiene (4
intentos desde 0,5 s ante errores de conexión, 429 y 5xx; `florast-stac/tests/retry.rs`).

## Parte vectorial — 2026-12-15

Comando: `cargo test --workspace --no-fail-fast`: **todas las pruebas pasan**, entre ellas las 14 de
`florast-vector` (9 unitarias, con una de propiedades de 64 casos, y 5 de punta a punta). Una prueba de
tiempos ya existente (`graph.rs`, cancelación con lecturas secuenciales) falló una vez con la máquina
cargada: el trabajo terminó antes de que llegara la cancelación. Pasa 3/3 sola y en la corrida completa
siguiente. `cargo clippy --workspace --all-targets -- -D warnings`: sin avisos (salvo el ya conocido de
`async-tiff`).

| Prueba | Resultado |
|---|---|
| Estadísticas zonales de punta a punta, presupuesto 24 MiB (`tests/zonal.rs`) | idénticas al cálculo directo píxel por píxel; pico ≤ límite; al terminar solo queda reservada la caché |
| Polígono en lon/lat sobre ráster UTM | mismo conteo que su versión UTM; solo se lee la ventana que cubre el polígono (1024×900 de 1300×900) |
| Cancelar durante el cálculo (4 000 polígonos, bloques de 64) | < 500 ms, sin CSV ni temporales |
| GeoJSON mayor que ¼ del límite (6 MB con 16 MiB) | `OutOfMemory` con mensaje claro, antes de leerlo |
| `tests/reference/compare_zonal.py` (2300×1700 px, 301 polígonos, límite 64 MiB) frente a GDAL + NumPy | **301/301 idénticos**, error relativo ≤ 1,6·10⁻¹⁴, polígonos en UTM y en lon/lat. FloRast 0,10 s; referencia 2,3 s |
| Mismo caso frente a QGIS (`QgsZonalStatistics`) | 300/301; el distinto es un polígono autointersectado (inválido), donde FloRast coincide con GDAL |
| `qgis/tests/test_zonal_qgis.py` en QGIS 4.4: algoritmo de Processing frente a `native:zonalstatisticsfb` | **294/294 polígonos válidos idénticos**, en modo aislado (0,62 s, incluye lanzar el proceso) y en proceso (0,14 s); nativo de QGIS: 2,58 s |
| Composición real con `aoi` (triángulo, enero de 2026, 280×229 px, 256 MiB) | grilla idéntica a la versión rectángulo; 26 662 píxeles de adentro idénticos; todo lo de afuera sin dato; máscara idéntica a `gdal_rasterize`; pico 104,4 MiB |

Los tiempos son de una sola corrida, en el mismo equipo y con el archivo ya en caché del sistema: sirven
de orientación, no como comparación formal de velocidad.

## Región grande y JPEG — 2026-12-15

| Prueba | Resultado |
|---|---|
| Mitad oeste de O'Higgins (102 Mpx, 146 escenas, 2 zonas UTM, red real), límite 1 GiB | terminó en 38,5 min; **pico real del heap 911 MiB** ≤ 1 024 MiB; subregión de diagnóstico idéntica en máscara y 99,998 % idéntica en valores |
| Orden de bloques por franjas (5 corridas, misma zona) | salidas idénticas píxel a píxel con el orden fila por fila |
| JPEG de dron (OpenAerialMap, 3 ventanas, 154 M valores) frente a GDAL 3.9.2 (libjpeg) | **92,5 % idénticos, 97,9 % con diferencia ≤ 1, máxima 4** (de 0 a 255); medias por banda a ≤ 0,12. JPEG pierde información y cada decodificador redondea distinto: no se puede exigir igualdad bit a bit. Se probó también `zune-jpeg`: 85,3 % idénticos, se descartó |
| Estadísticas por parcela sobre ese ortomosaico (105 parcelas) | conteo idéntico a GDAL + NumPy en todas; media a ≤ 0,24 % |
| Archivos de prueba JPEG de `image-tiff` (`crates/florast-io/tests/jpeg.rs`) | medias a < 0,3 de GDAL (RGB: 99,4 % idénticos; YCbCr con tablas compartidas: 88,3 %) |
| Compresión no soportada | error claro al abrir ("compresión X no soportada"), antes decía "archivo corrupto" al leer |

## Mosaico de archivos y LiDAR — 2026-12-18

Memoria (`tools/florast-bench/tests/memory_mosaic_lidar.rs`, heap real con el asignador instrumentado,
4 hilos, release):

| Caso | Datos | Límite | Heap |
|---|---|---|---|
| Mosaico de 3 archivos traslapados | 14 MiB | 8 MiB | +5,2 MiB |
| Mosaico de 12 archivos | 54 MiB | 8 MiB | +5,2 a 6,0 MiB |
| Mosaico de 12, reproyectado | 54 MiB | 8 MiB | +5,6 a 5,9 MiB (primera reproyección del proceso: hasta 9,2, por la tabla EPSG) |
| LAZ de 0,5 millones de puntos, media a 0,5 m | 14 MiB | 16 MiB | +5,5 MiB |
| LAZ de 4 millones de puntos | 114 MiB | 16 MiB | +5,7 MiB |

Exactitud (`tests/reference/compare_mosaic_lidar.py`, GDAL y PDAL de QGIS 4.4.0, límite 64 MiB, datos
sintéticos salvo `autzen.las`):

| Caso | Resultado |
|---|---|
| Mosaico de 6 DEM en la misma grilla, frente a `gdalwarp` | idéntico (2 441 200 píxeles) |
| Dos zonas UTM, bilineal y cúbico, frente a `gdalwarp -et 0` (exacto) | 100 % a ≤ 0,00013 m |
| Ídem, vecino más cercano | 99,9998 % (empates entre dos píxeles) |
| Ídem, frente a `gdalwarp` con su aproximación por defecto | diferencias de hasta 0,05 m (bilineal): son de la aproximación de GDAL |
| Dos ortomosaicos RGBA con bordes transparentes | idéntico |
| LAZ de 3 millones de puntos (máx., mín., media, conteo, media de suelo), frente a PDAL `binmode` | 100 % de las celdas a ≤ 0,00004 m; conteos idénticos |
| Ídem, con puntos justo en la línea entre celdas | 90,8 % de los conteos iguales: PDAL asigna esos puntos a la celda de arriba y FloRast a la de abajo |

Además: mismo resultado con 24 y 256 MiB; 60 archivos LAZ con bytes alterados sin ningún error interno;
archivos truncados, falsos o inexistentes con error claro; tras error o cancelación no quedan
temporales ni memoria reservada.

### Tiles de ortomosaico de dron — 2026-12-18

4 tiles sintéticos RGBA de 6000 × 6000 píxeles, con traslape y borde transparente irregular (549 MiB sin
comprimir; salida de 11 400 × 11 400), frente a `gdalwarp` (`tests/reference/compare_drone_tiles.py`).
RAM: memoria privada que agregó el proceso completo, en procesos nuevos.

| Formato | Límite 64 MiB | 128 MiB | 256 MiB | Resultado |
|---|---|---|---|---|
| Franjas, LZW | +57 a 62 | +98 | +155 | idéntico |
| Franjas, JPEG RGBA | +67 a 72 | +99 | +152 | 1,3 % de valores distintos |
| Teselas, JPEG RGBA | +56 a 59 | +98 | +148 | 1,3 % de valores distintos |

Con 64 MiB, el heap del motor (asignador instrumentado) subió de 34 a 39 MiB; el resto es del proceso
(hilos, asignador). En JPEG, 38 171 de 130 millones de píxeles difieren en más de 4: todos menos uno
tienen alfa distinta, en el borde semitransparente, donde `gdalwarp` mezcla las dos imágenes. Sin
comprimir y en teselas Deflate, idéntico a GDAL. Franjas comprimidas de 30 MiB: necesitan 256 MiB; de
más de 32 MiB se rechazan al abrir.

`florast-io/tests/strips.rs`: franjas de 1, 7, 29, 64 filas y una sola, con y sin compresión, exactas; 400
archivos alterados sin error interno.

## Superresolución — 2026-12-19

### Calidad

`tests/reference/compare_sr.py`. Escenas reales de ~10 × 10 km (O'Higgins, 2026-02-16; Santiago, 2026-02-06),
degradadas por promedio y reconstruidas (protocolo de Wald). Error: RMSE de reflectancia respecto de la banda
original, frente a la interpolación cúbica.

| Caso | Cambio del error | Correlación del detalle: cúbica → red |
|---|---|---|
| 20 m desde 40 m, agrícola | **−49,4 %** (de −29 % en B12 a −63 % en B8A) | 0,85–0,89 → 0,94–0,98 |
| 20 m desde 40 m, urbano | **−44,2 %** (de −17 % en B12 a −60 % en B8A) | 0,76–0,84 → 0,87–0,97 |
| 2,5 m desde 10 m, par de referencia de SEN2SR (una imagen) | −4,0 % | 0,44–0,48 → 0,48–0,52 |
| 10 m desde 40 m, agrícola | −2,0 % | 0,44–0,52 → 0,46–0,52 |
| 10 m desde 40 m, urbano | 0,0 % (B04 empeora 1,7 %) | 0,32–0,36 → 0,33–0,36 |

Límites: son dos zonas y una imagen de referencia; el protocolo de Wald supone que lo aprendido vale igual una
escala más abajo; y la red de 2,5 m no se entrenó para ir de 40 a 10 m. El RMSE no premia los bordes nítidos.

**Índices (2026-12-20).** Cambio del RMSE del índice frente a dos alternativas: ampliar el índice ya calculado
(cúbica) / calcularlo con las bandas ampliadas (a 10 m, con las de 10 m intactas).

| Índice (20 m desde 40 m) | Agrícola | Urbano |
|---|---|---|
| NBR | −44,4 % / −32,4 % | −6,2 % / −17,6 % |
| NDMI y NDBI | −48,6 % / −33,4 % | −19,6 % / −20,5 % |
| NDRE | −50,0 % / −53,8 % | −29,1 % / −51,9 % |
| MNDWI | −53,1 % / −31,7 % | −48,5 % / −19,9 % |

| Índice (×4) | Par de referencia, 10 m a 2,5 m | Agrícola, 40 a 10 m | Urbano, 40 a 10 m |
|---|---|---|---|
| NDVI | −2,8 % / −3,0 % | −0,9 % / −1,8 % | **+7,6 % / +7,0 %** |
| GNDVI y NDWI | −2,2 % / −2,7 % | +1,9 % / +0,9 % | **+5,3 % / +4,6 %** |
| SAVI | −2,8 % / −2,9 % | −2,6 % / −2,8 % | **+6,6 % / +6,5 %** |
| EVI (limitado a [−1, 1]) | −3,6 % / −0,2 % | −3,1 % / −3,2 % | **+8,5 % / +8,3 %** |

A 10 m la mejora es clara. A 2,5 m es marginal, y en zona urbana el índice puede salir peor que ampliado. El par
de referencia es la única prueba a la escala para la que se entrenó la red, y es una sola imagen.

**Redes propias y 5 m (2026-12-20).** RMSE × 10 000 en seis zonas que no se usaron para entrenar (Viña del Mar,
O'Higgins, Santiago, Lautaro, Maipú, Quillota), con la imagen empeorada al factor de cada producto:

| Producto | Ampliación común (cúbica) | Red de SEN2SR | FloRast |
|---|---|---|---|
| NDVI, ×2 (como de 10 a 5 m) | 500 | 507 | **435** |
| NBR, ×2 (de 20 a 10 m) | 530 | 361 | **238** |
| NDMI, ×2 (de 20 a 10 m) | 441 | 282 | **181** |
| NBR, ×4 (como de 20 a 5 m) | 866 | 757 (×2 y cúbica) | **578** |
| NDMI, ×4 (como de 20 a 5 m) | 678 | 608 (×2 y cúbica) | **484** |

En `compare_sr.py`, las bandas de 20 m a 10 m pasaron de 44–49 % a **60–62 % menos error** que la cúbica, y los
índices con SWIR, de 6–53 % a **44–72 %**. Con `super_resolve` y las escenas de `FloRast_pruebas` (prueba 03),
NBR a 5 m: −21 a −36 %; NDVI a 5 m: −9 a −22 %.

**Límite:** en la única imagen con 2,5 m reales (el par de referencia de SEN2SR), el NDVI a 5 m mejora solo de 390 a
370 (−5 %, la red de SEN2SR promediada da 375). Las cifras con imágenes empeoradas pueden ser optimistas.

### Memoria

`florast-bench/tests/memory_sr.rs`, asignador instrumentado, bandas sintéticas en teselas de 1024:

| Producto | Imagen (píxeles de 10 m) | Salida | Presupuesto | Heap agregado | Tiempo |
|---|---|---|---|---|---|
| 2,5 m | 512² | 32 MiB | 128 MiB | +54,5 MiB | 1,2 s (4 hilos) |
| 2,5 m | 2048² | 512 MiB | 128 MiB | +66,8 MiB | 19,2 s (4 hilos) |
| 2,5 m | 2048² | 512 MiB | 512 MiB | +119,0 MiB | 12,4 s (8 hilos) |
| 10 m | 1024² | 20 MiB | 256 MiB | +120,3 MiB | 3,6 s (4 hilos) |
| 10 m | 4096² | 320 MiB | 256 MiB | +165,1 MiB | 48,2 s (4 hilos) |
| 10 m | 4096² | 320 MiB | 512 MiB | +327,9 MiB | 30,5 s (8 hilos) |
| NDVI a 2,5 m (2026-12-20) | 2048² | 256 MiB | 128 MiB | +70,1 MiB | 20,7 s (4 hilos) |
| los diez índices a 10 m (2026-12-20) | 2048² | 160 MiB | 256 MiB | +144,9 MiB | 16,9 s (4 hilos) |
| NDVI a 5 m (2026-12-20) | 2048² | 64 MiB | 128 MiB | +75,0 MiB | 15,8 s (4 hilos) |
| las diez bandas a 5 m (2026-12-20) | 2048² | 320 MiB | 256 MiB | +141,2 MiB | 52,8 s (4 hilos) |
| los diez índices a 5 m (2026-12-20) | 2048² | 640 MiB | 256 MiB | +153,0 MiB | 82,0 s (4 hilos) |

### Valores

`florast-sr/tests/super_resolve.rs`: promedios iguales al dato original (±0,5 por redondeo), sin dato conservado,
bandas de 10 m intactas, mismo resultado con bloques de 512 y 80 píxeles y al recortar, y errores claros.
Cada índice es igual a su fórmula sobre las bandas afinadas (±1e-5, relativo si pasa de 1), con NaN sin dato.

## Pendiente (sin medir todavía)

| # | Prueba | Estado |
|---|---|---|
| 4, 5, 6, 9, 10 | dentro de QGIS | **hechas en Windows** (Fase 5). En Linux **no se harán** (decisión del usuario: sin pruebas en Linux) |
| 7 | cgroup de Linux sin OOM | **no se hará** (sin Linux; equivalente hecho con Job Object en Windows) |
| 8 | Disco lleno en un sistema de archivos real | **no se hará en Linux**; queda la inyección a nivel de motor |
| 6 | "cientos" de cancelaciones con red real desde Python | hechas 12 (más 300 locales en `leaks.rs` y 200 en `engine.rs`): cada una con red real tarda decenas de segundos |
