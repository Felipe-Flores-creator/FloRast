# FloRast — Documento de diseño (Fase 0)

Estado: **aprobado** el 2026-12-12; registros de las Fases 0 a 3 en §10 bis a §10 quinquies (última actualización: 2026-12-13).
Las secciones 1–10 son el diseño aprobado en la Fase 0; donde la implementación lo cambió, se indica. Las mediciones de FloRast están en los registros de cada fase, en `docs/STABILITY.md` y en `docs/BENCHMARKS.md`.

---

## 1. Resumen

FloRast es un motor ráster en Rust para el flujo concreto *STAC → COG/Zarr en la nube → reproyección/mosaico → cálculo por bloques → COG/Zarr*, con bindings de Python y un proveedor de Processing de QGIS. El requisito central es que **QGIS nunca se congele ni se cierre**. De ahí se derivan cuatro decisiones de arquitectura que condicionan todo lo demás:

1. **Toda ejecución ocurre fuera del hilo de la interfaz y con el GIL liberado.** La API de Python devuelve un objeto de trabajo de inmediato.
2. **Presupuesto de memoria global con reservas explícitas** (RAII): ningún buffer del motor existe sin una reserva previa, y si no cabe se espera (backpressure) en vez de exceder.
3. **Un único token de cancelación** que recorren todas las etapas (E/S async, decodificación, kernels, escritura), con escritura a temporal y renombrado atómico.
4. **Modo aislado por defecto en QGIS**: el motor corre en un proceso trabajador separado (binario Rust propio, no `multiprocessing`), así que ni un aborto nativo ni un OOM pueden matar QGIS.

---

## 2. Por qué hoy se congelan o se cierran los procesos pesados en QGIS

Análisis basado en la documentación oficial de PyQGIS, el issue tracker de QGIS y la lista de desarrolladores, más la inspección de QGIS 4.4.0 instalado en el equipo de desarrollo.

| # | Causa | Síntoma | Evidencia | Cómo lo evita FloRast |
|---|---|---|---|---|
| C1 | Cálculo en el hilo principal (scripts en la consola, complementos sin `QgsTask`, algoritmos con `NoThreading`) | "No responde"; clics encolados que luego disparan acciones inesperadas | Cookbook PyQGIS, cap. *Tasks*; el flag `Qgis.ProcessingAlgorithmFlag.NoThreading` existe en QGIS 4.4 y obliga a ejecutar en el hilo principal (verificado en `qgis/core/__init__.py` de la instalación local) | Nunca declaramos `NoThreading`; todo corre en `QgsTask`/hilo de Processing o en otro proceso |
| C2 | Extensión nativa que **retiene el GIL** durante el cálculo | Aunque el cálculo esté en un hilo, se congela todo el código Python del hilo principal (consola, Processing, complementos Python) | Mecanismo del GIL de CPython; PyO3 ofrece `Python::detach` (antes `allow_threads`, renombrado en PyO3 0.26) precisamente para esto | Todo punto de entrada nativo largo corre dentro de `py.detach(...)`; prueba automatizada de GIL (§9, prueba 5) |
| C3 | Acceso a `QObject`/widgets/`QgsProject`/capas desde un hilo secundario | Cierres aleatorios (crash), difíciles de reproducir | Cookbook PyQGIS: las tareas en segundo plano *nunca* deben usar QObjects del hilo principal; datos copiados antes de iniciar | El hilo de trabajo solo maneja datos planos (rutas, números, strings). Cargar la capa resultante ocurre en `finished()` / en el hilo principal |
| C4 | Excepción lanzada dentro de `QgsTask.run()` | Cierre de QGIS | Cookbook PyQGIS (el ejemplo guarda la excepción y la re-lanza en `finished()`) | `run()` captura todo y devuelve `False`; el error se muestra en `finished()` |
| C5 | Objetos de tarea/contexto/feedback recolectados por el GC mientras la tarea vive | Fallo silencioso o cierre | Bug #20711 (tarea creada dentro de una función); cookbook advierte que QGIS se cae si el `QgsTaskManager` no puede acceder al contexto/feedback | Referencias de tareas mantenidas a nivel de complemento hasta `finished()` |
| C6 | Funciones no seguras entre hilos llamadas desde Processing (p. ej. `print()` en versiones antiguas) | Cierre | Bug #19554 | Registro solo vía `QgsProcessingFeedback`/`QgsMessageLog` |
| C7 | Memoria sin tope: algoritmos que cargan rásters completos | El SO mata el proceso o `malloc` falla dentro de código C++ | Reportes de la calculadora ráster que lee el ráster completo en memoria; caché de GDAL que por defecto puede usar ¼ de la RAM; issue #57380 (caché alta que cierra QGIS al iniciar) | Presupuesto global, backpressure, asignaciones falibles (§6); además el modo aislado limita el daño a un proceso hijo |
| C8 | Aborto en código nativo (segfault, `abort`, panic con `panic=abort`) | Cierre inmediato, trabajo perdido | Naturaleza de C/C++/Rust en proceso | Rust con `panic=unwind` + `catch_unwind` en cada frontera; modo aislado para que incluso un fallo imprevisto mate solo al trabajador |
| C9 | `multiprocessing` dentro de QGIS en Windows | Se congela y **se abren nuevas instancias de QGIS** | Reporte en el tracker de force4qgis; causa: en QGIS `sys.executable` no es un intérprete Python normal | El trabajador aislado es un **ejecutable Rust propio** lanzado con ruta explícita; no se usa `multiprocessing` |

Huecos honestos: no encontré documentación oficial que cuantifique la latencia del bucle de eventos en QGIS ni un caso público medido de congelamiento por GIL en QGIS; C2 es una inferencia del mecanismo, que la prueba 5 verificará.

---

## 3. Estado del ecosistema (verificado en crates.io el 2026-12-12)

| Crate | Versión | Última act. | Licencia | Uso en FloRast | Observaciones verificadas |
|---|---|---|---|---|---|
| `async-tiff` (developmentseed) | 0.4.0 | 2026-09-18 | MIT OR Apache-2.0 | **Reutilizar**: parseo de IFD/GeoKeys, rangos de bytes de teselas, `AsyncFileReader` | Registro de decodificadores reemplazable (`DecoderRegistry`, trait `Decoder`). **Problemas**: (a) `zstd` es dependencia obligatoria y arrastra `zstd-sys` (C); (b) los decodificadores por defecto usan `Vec::new()` + `read_to_end` sin tope de tamaño de salida ni `try_reserve` |
| `tiff` (image-rs) | 0.11.3 | 2026-02-10 | MIT | Referencia / posible escritura | Compresiones opcionales por feature. Hay que verificar en Fase 1 si su encoder cubre escritura teselada con el orden de COG |
| `geotiff` (georust) | 0.1.0 | 2025-06-10 | MIT | No | Síncrono sobre `tiff`; poco activo |
| `zarrs` + `zarrs_object_store` | 0.23.14 / 0.7.1 | 2026-08 / 2026-12 | MIT OR Apache-2.0 | **Reutilizar** para Zarr v3 lectura/escritura | Feature `zstd` opcional (C); hay alternativas Rust en su árbol de codecs a evaluar |
| `ndarray` | 0.17.2 | 2026-01 | MIT OR Apache-2.0 | **Reutilizar** | — |
| `object_store` | 0.14.2 | 2026-09 | MIT/Apache-2.0 | **Reutilizar**: HTTP, S3, GCS, Azure, local | Lecturas por rango; reintentos configurables |
| `rayon` | 1.12.0 | 2026-04 | MIT OR Apache-2.0 | **Reutilizar**: pool de cómputo propio (no el global) | — |
| `tokio` / `tokio-util` | 1.54.2 / 0.7.20 | 2026-12 / 2026-10 | MIT | **Reutilizar**: E/S y `CancellationToken` | — |
| `stac` / `stac-io` (rustac) | 0.17.7 / 0.3.6 | 2026-10 / 2026-11 | MIT OR Apache-2.0 | **Reutilizar** para modelo STAC y búsqueda | `stac-io` depende de `reqwest` |
| `proj-core` | 0.13.1 | 2026-11 | MIT OR Apache-2.0 | **Candidato principal** de reproyección | Rust puro, sin `unsafe` ni build scripts (según su README), registro EPSG embebido, UTM 32601–32760. Joven (≈12 k descargas) |
| `proj4rs` (3liz) | 0.3.1 | 2026-11 | MIT OR Apache-2.0 | **Alternativa** | Rust puro, más adopción (≈1,8 M descargas), sin registro EPSG completo |
| `proj` (bindings a libproj) | 0.32.0 | 2026-11 | MIT OR Apache-2.0 | Solo como referencia en pruebas / feature opcional | C |
| `geoarrow` | 0.10.0 | 2026-11 | MIT OR Apache-2.0 | **Fuera del MVP** | Útil más adelante para zonas vectoriales; el MVP usa zonas ráster |
| `pyo3` / `numpy` | 0.30.1 / 0.30.0 | 2026-10 | MIT OR Apache-2.0 / **BSD-2-Clause** | **Reutilizar**; `maturin` para wheels | BSD-2 es compatible con distribuir bajo MIT/Apache; se declara en NOTICE |
| `thiserror` | 2.0.21 | 2026-09 | MIT OR Apache-2.0 | **Reutilizar** | — |
| `sysinfo` | 0.40.5 | 2026-11 | MIT | **Reutilizar**: RAM disponible, núcleos | Límites de cgroup se leen directamente de `/sys/fs/cgroup` (código pequeño, sin `cgroups-rs`) |
| `criterion` / `proptest` | 0.8.2 / 1.12.0 | 2026 | MIT OR Apache-2.0 | Benchmarks / propiedades | — |
| Decodificadores Rust puros | `flate2`(→`miniz_oxide`) 1.1.11, `weezl` 0.2.1 (LZW), `ruzstd` 0.9.1 (ZSTD), `zune-jpeg` 0.5.15, `image-webp` 0.2.5, `lerc-rs` 0.8.0 | — | MIT/Apache/Zlib | **Reutilizar** dentro de decodificadores propios acotados | `lerc` 0.2.1 y `jpeg2k` 0.11.0 son bindings a C → solo detrás de feature |

Proyectos de PyO3 0.26+: la función para liberar el GIL se llama `Python::detach` (antes `allow_threads`). Se usará la API actual.

### Datos reales del caso emblemático (verificados contra Earth Search el 2026-12-12)

- Catálogo: `https://earth-search.aws.element84.com/v1`, colecciones disponibles: `sentinel-2-l2a`, `sentinel-2-c1-l2a`, `sentinel-2-pre-c1-l2a`, `sentinel-2-l1c`. Se usará **`sentinel-2-c1-l2a`** (Collection 1).
- Búsqueda en un bbox aproximado de la Región de O'Higgins `[-72.1, -35.0, -70.0, -33.8]`, 2025-12-01/2026-02-28: **296 ítems**, 262 con nubosidad ≤ 40 %, en 8 teselas MGRS: `T19HCC, T19HCB, T19HDC, T19HDB, T19HBC, T19HBB` **y `T18HYH, T18HYG`**. Es decir, el caso emblemático **sí cruza dos zonas UTM (18S y 19S)**: el mosaico multizona es requisito del MVP, no un extra.
- Estructura de los COG (inspeccionada con `gdalinfo` de QGIS 4.4 / GDAL 3.13.3):
  - `B04.tif`: 10980×10980, UInt16, teselas **1024×1024**, DEFLATE + PREDICTOR=2, nodata 0, 4 overviews, **scale 0.0001, offset −0.1**.
  - `SCL.tif`: 5490×5490 (20 m), Byte, teselas **512×512**, DEFLATE + PREDICTOR=2, nodata 0.
- Consecuencias: (1) el predictor horizontal es obligatorio desde el día 1; (2) **NDVI debe aplicar scale/offset** antes de dividir (con offset −0.1 el NDVI sobre DN crudos es incorrecto); (3) SCL a 20 m se remuestrea con vecino más cercano/modo a la grilla de 10 m; (4) GDAL advierte que la definición de EPSG:32719 en las GeoKeys no coincide exactamente con el registro EPSG: FloRast debe tomar una política explícita (por defecto, usar el código EPSG) y documentar la diferencia.
- Orden de magnitud (estimación, no medición): un par B04+B08 completo sin comprimir son ≈ 2 × 241 MB y SCL ≈ 30 MB; 262 ítems ≈ 134 GB sin comprimir si se leyeran teselas MGRS completas. Con un tope de, por ejemplo, 2 GB, el caso emblemático es naturalmente ≫ 20× el presupuesto.

Entorno de desarrollo verificado: Windows 11, i5-1240P (16 hilos lógicos), 7,7 GB de RAM, QGIS 3.40.11, 4.0.3 y 4.4.0 instalados (todos con Python 3.12; QGIS 4.4 trae NumPy 2.5.4 y PyQt6 6.12). **Rust no está instalado** en el equipo (ver §11).

---

## 4. Qué se reutiliza y qué se construye

**Se reutiliza** (no se reinventa): parseo TIFF/IFD/GeoKeys (`async-tiff`), almacenamiento en la nube (`object_store`), Zarr (`zarrs`), STAC (`stac`, `stac-io`), transformaciones CRS (`proj-core`, con `proj4rs` como alternativa), arreglos (`ndarray`), paralelismo (`rayon`, `tokio`), bindings (`pyo3`, `numpy`, `maturin`), algoritmos de descompresión (crates Rust puros listados arriba).

**Se construye** (porque no existe con las garantías requeridas):

| Pieza | Por qué no basta lo existente |
|---|---|
| Decodificadores **acotados y falibles** registrados en `async-tiff` | Los de `async-tiff` crecen sin tope (riesgo de bomba de descompresión y de OOM) y no cuentan contra un presupuesto |
| `MemoryBudget` + reservas RAII + pool de buffers | No hay un crate que unifique presupuesto async (backpressure) y síncrono con contabilidad global |
| Planificador por bloques (DAG diferido, fusión, halos, orden de liberación) | Nada equivalente en Rust para ráster; dask/xarray son Python |
| Warp por bloque de salida (ventana de entrada exacta + margen del kernel) | No hay warper Rust puro; GDAL es C++ |
| Escritor COG en streaming con escritura atómica | Hay que verificar `tiff`; COG exige un orden de IFDs/teselas específico. Si `tiff` no lo cubre, se escribe un escritor pequeño y específico |
| Capa de cancelación/progreso/errores y modo aislado (binario trabajador + protocolo IPC) | Es el núcleo del requisito central |

**Decisión pendiente que requiere tu confirmación — `zstd` en `async-tiff`:**

| Opción | Costo | Riesgo |
|---|---|---|
| A. Aceptar `zstd-sys` (C compilado estáticamente con `cc`) | Cero trabajo | Viola "núcleo sin dependencias de C obligatorias"; exige compilador C para compilar desde fuente |
| **B. (recomendada)** Enviar PR upstream a `async-tiff` para hacer `zstd`/`jpeg-decoder` opcionales; mientras tanto `[patch.crates-io]` a un fork con ese cambio | Un PR pequeño | Mantener un fork temporal |
| C. Parser TIFF propio | Semanas | Reinventar algo que funciona: descartado |

---

## 5. Arquitectura

### 5.1 Crates del workspace

```
florast-core   RasterSpec, ChunkGrid, dtypes, Block, MemoryBudget, CancelToken,
               Progress, errores, DAG/planificador, pools rayon/tokio
florast-io     Lectura COG (async-tiff + decodificadores acotados), Zarr (zarrs),
               object_store, coalescencia de rangos, escritura COG/Zarr atómica
florast-warp   Transformaciones CRS (sobre proj-core, Rust puro), grillas de
               salida, reproyección por bloque (Warp), mosaico (Mosaic)
florast-ops    Álgebra de bandas, máscaras, reclasificación, focales, reducciones
               temporales, estadísticas
florast-stac   Búsqueda STAC mínima (POST /search paginado, con reintentos), ítems,
               día solar; `composite`: el caso emblemático como función de biblioteca
florast-vector Polígonos sin GDAL (GeoJSON en streaming), rasterizado por bloques,
               máscara de polígonos (recorte) y estadísticas zonales
florast-lidar  LAS/LAZ → ráster por bloques con índice temporal en disco (§10 decies)
florast-py     Bindings PyO3 (abi3), paquete de Python `florast` (incluye el modo aislado)
florast-worker Trabajador en proceso separado (JSON por líneas); va dentro de la wheel
florast-qgis   Complemento QGIS (Python puro) con proveedor de Processing (`qgis/florast_qgis`)
```

### 5.2 Modelo de datos

- `RasterSpec { width, height, bands, dtype, nodata, transform: Affine, crs: Crs, scale_offset }` — `dtype ∈ {u8,u16,i16,u32,i32,f32,f64}`.
- `ChunkGrid { block_w, block_h, … }` alineada por defecto con las teselas de la grilla de salida (y, para lectura, con las teselas internas del origen).
- `Block<T> { data: ArrayViewMut2<T> sobre un buffer del pool, valid: máscara de bits, window, _reservation }` — el bloque posee su reserva de memoria; al soltarlo se devuelve el buffer al pool y la reserva al presupuesto.

### 5.3 Grafo diferido

*(Implementado en la Fase 3: `florast-core::graph`. Cambios respecto del diseño original marcados con "Cambio".)*

Un `Raster` es una expresión diferida: fuente (banda de un `BlockSource`, en unidades físicas), constante, aritmética, comparaciones y lógica, `select`, `is_in`, `fill_nodata`, funciones por píxel (`PixelFn`), operaciones focales (`FocalKernel`, con radio) y reducciones de varias entradas (`Reducer`). Declarar no lee ni calcula nada. `map_job(salidas, destino)` lo compila a un `MapJob` del motor:

1. **Validación previa** (antes de leer un byte): bandas existentes, número de bandas de salida, misma grilla, georreferencia para los focales y memoria por bloque (§6.5). *(Pendiente para la Fase 4: CRS, permisos del destino antes de empezar.)*
2. **Fusión** — **Cambio:** en vez de un cierre por píxel (lento: un recorrido del árbol por píxel), el árbol se compila a un **programa de registros del ancho de una fila**. Cada instrucción procesa una fila entera, sin intermedios del tamaño del bloque. Las subexpresiones comunes (el mismo nodo usado dos veces) se evalúan una vez. Las **reducciones temporales también se fusionan**: por píxel se juntan los valores válidos de las N entradas en un vector pequeño, sin materializar las N series.
3. **Halos**: una operación focal se materializa sobre la región de salida ampliada por su radio (fuera del ráster, sin dato). Los radios anidados se suman y las fuentes se leen con ese halo, recortado al ráster (`MapJob::with_halo`). El costo de las áreas focales se declara al motor (`MapJob::with_scratch`) y se reserva antes de lanzar el bloque.
4. **Semántica de valores**: todo en `f64`; el nodata de las fuentes pasa a NaN y se propaga. Los resultados no finitos (división por cero) pasan a NaN. Las comparaciones dan 1/0, o NaN si falta un dato. Salida entera: redondeo al más cercano, saturación al rango del tipo y nodata obligatorio si hay píxeles sin dato.
5. **Orden** — **Cambio:** las reducciones temporales cargan **todas las escenas de un bloque a la vez** (cada fuente es una entrada del bloque). Es correcto y acotado, pero el costo por bloque crece con el número de escenas (medido: 15 MiB por escena de 3 bandas con teselas de origen de 1024²). Ver la deuda técnica de §10 quinquies.

`Warp` es de la Fase 4. Mientras tanto, `Upsample` (`florast-core::adapt`) lee una banda en una grilla k veces más fina y alineada (SCL de 20 m sobre 10 m), exacto por repetición de píxeles.

### 5.4 Modelo de hilos

```
Hilo del llamador (Python/QGIS)  ── no hace trabajo; recibe un Job y vuelve
Hilo coordinador (1, Rust)       ── posee el plan; despacha bloques; agrega progreso
Runtime tokio (2–4 hilos)        ── solo E/S: object_store, STAC, escritura; nunca cómputo
Pool rayon propio (N hilos)      ── decodificación, warp, kernels, codificación
```

- `N = max(1, núcleos_lógicos − 1)` por defecto, configurable. Pool propio (no el global de rayon) para no interferir con otras librerías del proceso.
- Paso tokio→rayon por canal acotado; rayon→tokio por `oneshot`. El executor async nunca ejecuta cómputo.

### 5.5 Integración Python

*(Implementado en la Fase 5: crate `florast-py`, paquete `florast`. Cambios respecto del diseño original marcados con "Cambio".)*

- Las funciones que procesan (hoy `florast.composite(...)`) **devuelven de inmediato** un `florast.Job`. **Cambio:** no hay un paso `execute_async()` aparte: declarar y lanzar es una sola llamada, porque la preparación (búsqueda STAC, apertura de COG, grafo) también corre en el hilo del trabajo (`Engine::spawn_prepared`), se cancela igual que el cálculo y publica su etapa en el progreso.
- `Job.progress()` y `Job.cancel()` solo leen o escriben un estado compartido; `Job.wait(timeout)` y `Job.result()` esperan dentro de `py.detach(...)` (GIL liberado). `Job.result()` lanza la excepción tipada del error (`CancelledError`, `NetworkError`, `OutOfMemoryError`…, todas subclases de `florast.FloRastError`) y se puede pedir varias veces. Soltar un `Job` sin esperar lo cancela.
- Progreso por **sondeo** más un callback opcional (`on_progress`) que se llama como máximo cada 100 ms desde un hilo del motor tomando el GIL un instante; sus excepciones van a `sys.unraisablehook` y no detienen el trabajo. En QGIS se usa el sondeo, para que Rust nunca necesite el GIL.
- Todo punto de entrada pasa por `catch_unwind`: un panic llega como `florast.InternalError`.
- `florast.Engine(memory_mib, threads)` comparte pool, runtime y presupuesto entre trabajos; sin motor explícito se usa uno compartido con memoria automática, creado en el primer uso (no al importar).
- Wheels `abi3` para Python ≥ 3.10 (QGIS 3.40/4.x usan 3.12), sin `extension-module` (PyO3 0.30 usa la variable `PYO3_BUILD_EXTENSION_MODULE`).
- Pendiente: lectura sin copias hacia NumPy (no la necesita el caso emblemático ni el complemento).

### 5.6 Integración QGIS

*(Implementado en la Fase 5: `qgis/florast_qgis`.)*

- Proveedor de Processing `florast` con el algoritmo `florast:composite` ("Composición temporal de índice espectral (Sentinel-2)": región, fechas, NDVI/NDWI/NBR/EVI, mediana/media/mín/máx/conteo, máscara SCL, nubosidad máxima, resolución; avanzados: memoria, modo aislado, omitir escenas ilegibles, catálogo). Sin `NoThreading`. **Pendiente:** índice espectral sobre capas locales, mosaico/reproyección y estadísticas zonales como algoritmos propios.
- `processAlgorithm` (hilo de Processing): lanza el trabajo y entra en un bucle de espera corta (`job.wait(0.1)`), que en cada iteración consulta `feedback.isCanceled()` y reporta `setProgress()`/`setProgressText()`; al final, los avisos (escenas omitidas) con `pushWarning()`. Nunca toca la interfaz.
- Carga de la capa de salida: mediante el mecanismo estándar de salidas de Processing (en el hilo principal).
- El complemento carga el motor sin que un fallo de importación afecte a QGIS (`engine.py`): busca `florast` en el Python de QGIS y luego en `ext/` dentro del complemento; si falta, el algoritmo falla con un mensaje que explica cómo instalarlo.
- **Modo aislado (por defecto)**: `florast.isolated` lanza `florast-worker` (ejecutable Rust incluido en la wheel en `florast/bin/`, ruta explícita; nunca `sys.executable` ni `multiprocessing`, ver C9) sin ventana de consola. Protocolo: JSON por líneas sobre stdin/stdout (pedido; `started`, `progress` (al cambiar la etapa o los bloques), `log`, `result`/`error`; `cancel` por stdin). **Cerrar stdin también cancela**: si QGIS muere, el trabajador no sigue solo. Cancelación: mensaje `cancel` → espera de gracia (1 s) → terminación forzada. Si el trabajador muere, `WorkerError` con el código de salida y el final de stderr, y el padre borra el temporal del trabajador (su nombre lleva el pid del trabajador, así que solo se borra ese). Códigos de salida: 0 éxito, 1 error, 2 cancelado, 3 pedido no válido.
- Costo de cada modo: ver `STABILITY.md`, Fase 5.

---

## 6. Modelo de memoria

*(Implementado en la Fase 2; esta sección describe lo implementado. Cambios respecto del diseño original marcados con "Cambio".)*

### 6.1 Presupuesto

- `MemoryLimit::Auto` = `0,5 × min(memoria disponible, memoria libre del cgroup)` al crear el motor, con un mínimo de 64 MiB; sin techo. La memoria del sistema y el cgroup (v1 y v2) se leen con `sysinfo` 0.40.5 (MIT). `MemoryLimit::Bytes(n)` para un límite fijo.
- **Cambio:** en Windows, `Auto` **no ve** el límite de un Job Object (no hay forma segura de consultarlo sin código `unsafe` propio; `win32job` no consulta el job del proceso actual). En el modo aislado (Fase 5), el complemento fija el límite del job **y** pasa un `MemoryLimit::Bytes` explícito al trabajador.
- Un presupuesto por motor, compartido por todos sus trabajos.

### 6.2 Contabilidad

- Toda memoria grande del motor está cubierta por una `Reservation` (RAII) obtenida **antes** de reservarla; al soltarse vuelve al presupuesto. Lo reservado nunca es menor que lo vivo.
- **Cambio (más simple que el diseño original):** no hay esperas dentro de rayon. La única espera dentro de tokio es la de las lecturas secuenciales (§6.7), asíncrona y acotada. El coordinador calcula el **costo exacto** de cada bloque antes de lanzarlo y lo reserva entero, sin bloquear (`try_reserve`). Si no cabe, deja de lanzar bloques hasta que otros terminen: eso es el backpressure. Los bloques se lanzan en orden y el siguiente a escribir siempre tiene su reserva, así que no hay bloqueo mutuo.
- Costo de un bloque = cargas que inicia + `max(cálculo, codificación)`:
  - **cargas** (por fuente, las da `ReadPlan::cost`): bytes a leer (rangos ya agrupados, conocidos por los índices de teselas antes de pedirlos) + por tesela nueva, 2 × su tamaño decodificado (salida del descompresor y conversión de tipo, vivas a la vez);
  - **cálculo**: bloques de entrada decodificados + memoria temporal declarada por la función (`MapJob::with_scratch_per_pixel`; por defecto 8 bytes por banda de entrada) + bloque de salida;
  - **codificación**: bloque de salida + cota del codificador (`BlockEncoder::cost`: buffers intermedios, salida de capacidad fija igual a la cota de zlib, estado del compresor).
- La reserva se reparte: cada carga recibe su parte (`Reservation::split`) y la conserva mientras viva (las teselas compartidas pueden vivir más que el bloque); tras codificar, la reserva del bloque se reduce al tamaño del resultado codificado (`shrink_to`) hasta que se escribe.
- Lo que el motor no controla (estructuras de tokio, `hyper`/`reqwest`/`rustls`, metadatos, canales) queda fuera. **Medido** con un asignador global instrumentado (prueba 7): en todas las corridas, incluida la lectura HTTPS de una escena completa, el heap creció **menos** que el presupuesto, porque los costos son cotas superiores. Margen documentado: 4 MiB (`docs/STABILITY.md`).

### 6.3 Caché de teselas y cargas compartidas *(nuevo en la Fase 2)*

- Caché LRU de teselas decodificadas, por motor; tope por defecto: 25 % del presupuesto (`EngineOptions::cache_fraction`).
- Cada entrada es una **carga compartida** (`futures::Shared`): el primer bloque que necesita una tesela registra la carga (desde el coordinador, en orden) y los siguientes, aunque estén en vuelo al mismo tiempo, esperan la misma. La descompresión de cada tesela va al pool rayon (`ComputePool::run`, `rayon → tokio` por `oneshot`), así que varias teselas de un bloque se descomprimen en paralelo y el runtime de E/S nunca calcula.
- Cada tesela lleva su propia reserva; desalojarla no libera memoria que alguien siga usando. El coordinador pide memoria a la caché (`Reclaim`) solo si un bloque no cabe **y** no hay bloques en vuelo; si los hay, espera a que terminen (vaciar la caché en ese momento hacía releer teselas: medido en `docs/BENCHMARKS.md`).
- Una carga fallida no se reutiliza (la siguiente consulta vuelve a cargar).

### 6.4 Asignaciones falibles y bombas de descompresión

- Los decodificadores propios reservan exactamente `ancho × alto × bytes_por_muestra × muestras` con `Vec::try_reserve_exact` y **rechazan** cualquier salida mayor (archivo corrupto o malicioso). Los bloques, las teselas de salida y el buffer de compresión también se reservan de forma falible. Un fallo de reserva es `FloRastError::OutOfMemory` con contexto, nunca un aborto (verificado bajo un Job Object con límite menor que el presupuesto: `docs/STABILITY.md`).

### 6.5 Comprobación previa

Antes de lanzar cada bloque se comprueba que su costo cabe en el límite total; si no, el trabajo falla de inmediato con `OutOfMemory` ("el bloque N (X MiB; el límite de memoria es Y MiB). Aumente el límite de memoria o reduzca el tamaño de bloque"), sin salida parcial. El costo incluye los halos de los focales (Fase 3) y, en las lecturas secuenciales, la salida de todos los miembros (Fase 4).

### 6.6 Coalescencia de lecturas *(Fase 2)*

- Los rangos de bytes de las teselas que faltan para un bloque se agrupan con `object_store::coalesce_ranges` (distancia máxima configurable, `StoreOptions::coalesce_gap`, por defecto 1 MiB como `object_store`). La misma regla se replica para el planificador (`merge_ranges`) y una prueba comprueba que coinciden.
- Las lecturas remotas se reintentan con backoff exponencial cuando el **cuerpo** de la respuesta falla (conexión cortada, cuerpo truncado), que `object_store` no reintenta.

### 6.7 Lecturas secuenciales: pilas y mosaicos *(Fase 4)*

- Problema medido en la Fase 3: una reducción temporal carga a la vez la tesela de origen de cada escena (≈ 15 MiB por escena y banda en un bloque de 512²); con 30 escenas un bloque no cabe en un presupuesto razonable.
- `florast_core::sequential_plan` lee los miembros de una fuente compuesta **uno a uno** y los combina en el bloque de salida (`Combine`). Lo usan `Stack` (pila de bandas: una por día) y `florast_warp::Mosaic` (gana la primera escena con dato). Costo del bloque: `máx(carga) + máx(decodificado) + salida` en lugar de sumas. Las lecturas secuenciales se anidan: una pila de mosaicos lee un día por vez y, dentro del día, una escena por vez.
- El coordinador planifica los miembros solo para el costo. Cada miembro se **vuelve a planificar justo antes de cargarlo**: así comparte las cargas en vuelo de otros bloques. Con los planes hechos en el coordinador y arrancados mucho después, dos bloques leían la misma tesela dos veces (medido: 915 MiB leídos contra 389 MiB).
- La carga de cada miembro usa una parte de la reserva del bloque. Si la carga anterior dejó teselas en la caché (con su propia reserva), la reserva se repone antes del miembro siguiente: espera asíncrona, pidiendo a la caché que libere, atenta a la cancelación y **acotada a 30 s**. Si no obtiene la memoria en ese plazo, falla con un `OutOfMemory` claro en vez de colgarse (bloques que se esperan entre sí).
- Si el motor abandona la lectura (cancelación o error), un guardia cancela las decodificaciones que estén en el pool.

---

## 7. Cancelación, progreso y escritura segura

- `CancelToken` (envoltorio de `tokio_util::sync::CancellationToken` + `AtomicBool` para consultas baratas en kernels).
- E/S: cada futuro corre en `select!` contra el token; al cancelar, el futuro se suelta y la petición HTTP se aborta.
- Cómputo: kernels revisan el token cada fila (o cada K píxeles en kernels caros), garantizando trabajo entre revisiones muy por debajo de 1 s para bloques razonables; se medirá.
- Salidas: se escriben a `<destino>.florast-tmp-<id>`; al terminar con éxito, `fsync` + renombrado atómico al destino. Al cancelar o fallar, se borra el temporal. En Windows, si QGIS tiene el destino abierto, el renombrado falla con un error explícito (no se sobrescribe a medias).
- Progreso: `Progress { fraction, stage, blocks_done, blocks_total, eta }`, emitido con frecuencia limitada.

---

## 8. Modelo de errores

- `FloRastError` (`thiserror`) con variantes tipadas y contexto: `Network { url, attempt, source }`, `CorruptFile { url, detail }`, `Unsupported { what, suggestion }`, `OutOfMemory { needed, budget }`, `Io { path, source }`, `Cancelled`, `SceneSkipped`, `Internal { panic_message }`.
- Política de escenas: `OnSceneError::Fail | Skip` (por defecto `Skip` con registro); el resultado lista las escenas omitidas.
- Red: reintentos con backoff exponencial y jitter (configuración de `object_store` + capa propia para lecturas de rango truncadas).
- Panics: `panic = "unwind"` en todos los perfiles; `catch_unwind` en cada punto de entrada PyO3 y en los límites de hilos propios (coordinador, tareas). Prohibidos `unwrap`/`expect` en código de librería (lint `clippy::unwrap_used`, `clippy::expect_used` en `deny`).
- Archivos malformados: fuzzing con `cargo fuzz` sobre el lector TIFF y los decodificadores (nota: `cargo fuzz` requiere nightly y en la práctica Linux/macOS; en Windows se correrá en CI Linux).

---

## 9. Plan de verificación (resumen; detalle en el prompt del proyecto)

Exactitud contra NumPy/rasterio/`gdalwarp` (GDAL 3.13.3 de QGIS disponible localmente como referencia), `proptest`, invariancia al tamaño de bloque/hilos; estabilidad (latencia del bucle de eventos p99 < 100 ms, GIL, cancelación < 1 s cientos de veces, 20× memoria + cgroup, inyección de fallos, muerte del trabajador, ejecuciones repetidas); rendimiento con `criterion` frente a `gdalwarp`, rioxarray+dask y odc-stac/stackstac. Todos los resultados, también los desfavorables, en `docs/BENCHMARKS.md` y `docs/STABILITY.md`.

---

## 10. Riesgos

| Riesgo | Impacto | Mitigación |
|---|---|---|
| `zstd` C obligatorio en `async-tiff` | Viola restricción | Opción B de §4 |
| Precisión de `proj-core` (joven) frente a PROJ | Desplazamientos en warp | Prueba de exactitud contra `pyproj`/PROJ en Fase 0–4 (miles de puntos en UTM 18S/19S y WGS84); `proj4rs` como alternativa detrás del mismo trait |
| Discrepancia GeoKeys vs EPSG en Sentinel-2 | Diferencias sub-píxel frente a GDAL | Política explícita y documentada |
| Mediana temporal = memoria proporcional a nº de fechas por bloque | Presión de memoria | El tamaño de bloque se deriva del presupuesto; alternativa de mediana aproximada (histograma para enteros escalados) documentada como opción |
| Empaquetar un binario trabajador en la wheel con `maturin` | Modo aislado | Verificar en Fase 5; alternativa: wheel con el binario como dato del paquete |
| Diferencias PyQt5 (QGIS 3.40) vs PyQt6 (QGIS 4.x) | Complemento | Usar solo `qgis.PyQt` y APIs de `qgis.core`; probar en ambas |
| Disponibilidad de red/Earth Search en CI | Pruebas inestables | Fixtures locales y un servidor HTTP de pruebas con fallos inyectados; red real solo en pruebas marcadas |
| Equipo de desarrollo con 7,7 GB de RAM | Benchmarks grandes | Los tamaños se adaptan; se reporta el hardware con cada número |

---

## 10 bis. Registro de la Fase 0 (hallazgos durante el prototipo)

Diseño aprobado por el usuario el 2026-12-12, con la opción B para `zstd`.

1. **`zstd` opcional en `async-tiff` (opción B) — hecho localmente.** En `vendor/async-tiff`, feature `zstd` (activa por defecto para no cambiar el comportamiento original) que condiciona 4 puntos de `src/decoder.rs`; se aplica con `[patch.crates-io]`. Pendiente: proponer el cambio upstream (acción pública: requiere aprobación del usuario).
2. **El decodificador LZW de `async-tiff` 0.4.0 hace `expect("failed to decode LZW data")`.** Un TIFF LZW corrupto provoca un panic. Lo reemplaza el decodificador acotado de `florast-io` (`decode.rs`). Vale la pena reportarlo upstream.
3. **`async-tiff` 0.4.0 no recorta las teselas de borde**: entrega siempre `tile_width × tile_height`, con relleno. `florast-io` recorta al área válida.
4. **Rama de teselas *planar* de `async-tiff`**: `Vec::with_capacity(total_size)` con tamaños sacados de la cabecera, así que una asignación enorme podría abortar el proceso. Mitigación prevista para la Fase 1: validar las dimensiones de la IFD contra el presupuesto antes de decodificar.
5. **TLS: `object_store` 0.14 con la feature `http` fuerza `aws-lc-rs` (C).** Solución: `object_store` con `http-base` + `reqwest`, y `reqwest` 0.13 con `rustls-no-provider`, más un proveedor criptográfico elegido por feature. En el prototipo se usa `rustls-graviola` 0.4.6 (Rust puro con ensamblador en línea, sin compilador de C), que **exige en x86_64 las instrucciones aes, ssse3, avx, avx2, adx, bmi2 y pclmulqdq**. Se verifican al iniciar y, si faltan, el error es claro. **Decisión abierta para la Fase 2:** CPUs sin AVX2 (algunos Celeron/Pentium/Atom) no podrían usar HTTPS con este backend. Alternativas: `ring` (C/asm; con wheels precompilados el usuario no compila nada) o TLS nativo del sistema.
6. **Toolchain en Windows: la variante GNU de rustup no basta.** `windows-sys` 0.61 (vía `getrandom`/`tokio`) usa *raw-dylib*, que en `*-windows-gnu` invoca `dlltool`, y este necesita el ensamblador `as`, que rustup no incluye (verificado: `dlltool … CreateProcess: No such file or directory` al ejecutar `self-contained\as`). Hace falta MSVC Build Tools (lo estándar para Rust en Windows y para extensiones de Python compatibles con el Python de QGIS) o binutils de MinGW-w64.

7. **Toolchain resuelta**: se instaló Visual Studio Build Tools 2022 (workload VCTools) y la toolchain `stable-x86_64-pc-windows-msvc` (rustc 1.100.1) quedó por defecto.

### Resultado del prototipo de Fase 0 (2026-12-12)

- `cargo test -p florast-io`: 6/6 pruebas pasan (ida y vuelta Deflate/LZW, rechazo de bomba Deflate de 1 MiB, entradas corruptas sin panic, tamaño excesivo y dimensiones cero rechazados). `cargo clippy -p florast-io --all-targets -- -D warnings` y `cargo fmt --check`: sin avisos en `florast-io`. El único aviso viene de `async-tiff` (importación sin uso cuando `lerc`/`webp` están desactivadas) y ya existía en el original.
- **Lectura real comparada con GDAL 3.13.3** (`gdal_translate -srcwin … -of ENVI`) sobre `S2A_T19HBB_20260226T145224_L2A` de Earth Search:

  | Archivo | Tesela | Tamaño | Resultado |
  |---|---|---|---|
  | `B04.tif` (u16, DEFLATE+predictor, 1024²) | (5, 5) interior | 1024×1024 | **idéntico byte a byte** |
  | `B04.tif` | (10, 10) borde | 740×740 (recortada) | **idéntico byte a byte** |
  | `SCL.tif` (u8, 512²) | (5, 5) | 512×512 | **idéntico byte a byte** |

  Tiempos de una sola corrida, desde Chile, con un cliente HTTP sin ajustar (no es un benchmark): apertura ≈ 0,8–1,0 s; tesela de 1024² ≈ 1,0–1,2 s.
- **Precisión de reproyección** (`prototypes/proj-accuracy`): 3.600 puntos en lon −73,5…−69,5 y lat −35,8…−33,2, comparados con pyproj 3.8.0 / PROJ 9.8.1:

  | Transformación | proj-core 0.13.1 (máx) | proj4rs 0.3.1 (máx) |
  |---|---|---|
  | WGS84 → UTM 19S | 7,5 µm | 7,5 µm |
  | WGS84 → UTM 18S | 7,7 µm | 7,7 µm |
  | UTM 18S → UTM 19S | 1,3 µm | 1,3 µm |
  | Ida y vuelta 4326↔32719 | 7,1 µm | 7,1 µm |

  Las dos librerías difieren entre sí solo en el último decimal del CSV (1e-6 m), y la resolución de la prueba la limita esa impresión. Ambas sobran para píxeles de 10 m. **Decisión:** `proj-core` como implementación principal, por su registro EPSG embebido (STAC y GeoKeys entregan códigos EPSG), detrás de un trait propio; `proj4rs` queda como alternativa. Esta prueba cubre solo UTM/WGS84 en Chile central. Otras proyecciones y datums se validarán en la Fase 4.

## 10 ter. Registro de la Fase 1 — núcleo seguro (2026-12-12)

### Qué se hizo
- `florast-core`: `DType`/`Element`, `RasterSpec` (con `Affine`, `Crs`, `ScaleOffset`), `ChunkGrid`/`Window`, `BlockData` (`(bandas, filas, cols)`, reserva falible), `FloRastError`, `CancelToken`, `Progress` (≤ 10 Hz por defecto, ETA), `panic::catch`, y el motor `Engine`/`MapJob`/`JobHandle` (§5.4: coordinador + tokio solo E/S + pool rayon propio de `núcleos − 1`, bloques en vuelo acotados, escritura en orden, token hijo para detener tareas hermanas ante un error, vaciado acotado de tareas en vuelo).
- `florast-io`: `CogSource` (local, `file://`, `http(s)://`; subventanas; scale/offset desde `GDAL_METADATA`; PixelIsPoint), `CogWriter` (COG en streaming: cabecera fantasma `LAYOUT=IFDS_BEFORE_DATA`/`BLOCK_ORDER=ROW_MAJOR`, IFD antes de los datos, TIFF o BigTIFF según tamaño, Deflate + predictor 2 para enteros, GeoKeys, `GDAL_NODATA`; temporal en el mismo directorio + `sync_all` + renombrado atómico; borrado del temporal si no se confirma), lector protegido `guard.rs`, `StoreOptions` (reintentos y tiempos de espera).
- `florast-ops`: `ndvi` (reflectancia con scale/offset, nodata → NaN, denominador 0 → NaN, revisa el token cada 32 filas).
- Herramientas: `examples/ndvi.rs`, `examples/cog_info.rs`; verificación en `tests/reference/` (Python de QGIS: GDAL 3.13.3 + NumPy).

### Criterios de aceptación de la Fase 1

| Criterio | Resultado |
|---|---|
| NDVI coincide con NumPy | **Sí, exacto (diferencia 0)** en 4 casos: 3 ventanas reales de `S2A_T19HBB_20260226T145224_L2A` (3000×2500, 2900×2300 y 2980×2880; teselas de salida de 512 y 256 desalineadas respecto de las de origen de 1024) y un par local con 383.000 píxeles nodata (incluido denominador 0), con máscara idéntica. Las entradas locales eran COG de GDAL con LZW y ZSTD |
| El COG pasa el validador | **Sí:** `validate_cloud_optimized_geotiff.py` (GDAL 3.13.3, `full_check=True`) sin errores en las 4 salidas. Un aviso: sin overviews internas (deuda conocida) |
| Pruebas de cancelación y de errores | **Sí:** ver `docs/STABILITY.md` (peor latencia de cancelación ≈ 3–5 ms; 0 salidas parciales; errores tipados y claros) |

Rendimiento observado (una corrida, no es benchmark): NDVI de 3000×2500 px leyendo de S3 desde Chile, 3,9 s.

### Decisiones
1. **Defensa contra archivos corruptos en tres capas:** (a) cada llamada a `async-tiff` va en `catch_unwind` y se convierte en `CorruptFile`; (b) un lector protegido recorta cada rango al tamaño real del archivo (`HEAD`) y pone un tope de 256 MiB por petición; (c) se parchea `async-tiff` en los dos puntos donde una cabecera corrupta provocaba una reserva gigante, que **aborta** y no se puede atrapar (ver `vendor/README.md`).
2. **`http://` se permite solo si el usuario lo pide explícitamente.** `object_store` lo bloquea por defecto con un error opaco ("builder error"); se descubrió al probar contra un servidor local.
3. **Un servidor sin HTTP Range** da `Unsupported` con sugerencia, no un "error de red".
4. **`BlockData` deja de ser `#[non_exhaustive]`:** otros crates necesitan recorrer todas sus variantes.
5. **GeoKeys de salida:** EPSG 4000–4999 se trata como geográfico y el resto como proyectado. Es una heurística documentada; en la Fase 4 se reemplaza por el registro EPSG de `proj-core`.

### Deuda técnica pendiente
- Overviews internas del COG (aviso del validador) y predictor 3 para flotantes.
- Teselas de origen leídas varias veces cuando la grilla de salida no está alineada (sin caché de teselas): Fase 2.
- Presupuesto de memoria explícito (hoy solo se acotan los bloques en vuelo): Fase 2.
- Fuentes con configuración planar y más de una banda: no soportadas.
- El gancho de panic por defecto imprime en stderr los panics capturados: en la Fase 5 se instalará un gancho que los mande al registro.
- Licencias del workspace: resuelto el 2026-12-15 con una licencia propia; **reemplazada por MIT el 2026-12-19** (la de GDAL), por decisión del autor.
- Reportar y proponer upstream los defectos de `async-tiff` (requiere aprobación).

## 10 quater. Registro de la Fase 2 — memoria y paralelismo (2026-12-13)

### Qué se hizo
- `florast-core`: `MemoryBudget`/`Reservation`/`MemoryLimit` (§6.1–6.2), `TileCache` con cargas compartidas (§6.3), `ComputePool` (cómputo desde código async sin bloquear el runtime), plan de lectura con costo (`BlockSource::plan` → `ReadPlan { cost, start }`), costo del codificador (`BlockEncoder::cost`), memoria temporal de la función (`MapJob::with_scratch_per_pixel`), tiempos por etapa en `JobOutput::stages`, `FloRastError::duplicate`. Hilos de E/S bloqueantes de tokio acotados a 32 (por defecto eran 512).
- `florast-io`: planificación de lecturas desde la caché, carga agrupada por bloque y descompresión por tesela en el pool, coalescencia (§6.6), reintento de lecturas truncadas, `IoStats` (peticiones, bytes, reintentos), compresión Deflate con salida de capacidad fija.
- `tools/florast-bench` (no se publica): asignador instrumentado, generador de datos sintéticos, `memtest`, `memtest_url`, `speedup`, `allocbench`. `tests/reference/job_limit.py`: prueba de límite estricto con Job Object.
- MSRV: 1.88 → **1.95** (exigida por `sysinfo` 0.40).

### Criterios de aceptación de la Fase 2

| Criterio | Resultado |
|---|---|
| Prueba de 20× la memoria | **Sí.** Heap medido con asignador instrumentado ≤ presupuesto en todas las corridas: sintético 40,5× (4 MiB), CI 24,5× (4 MiB), **escena real completa por HTTPS 28,7× (32 MiB, heap +12,7 MiB)**. Ver `docs/STABILITY.md` |
| Prueba de cgroup sin OOM | **Parcial.** En Windows se hizo el equivalente: Job Object con límite estricto de memoria por proceso: termina bien con 20 MiB para 512 MiB de datos (32×), y con un límite mal configurado (menor que el presupuesto) el proceso **no se cae**: devuelve `OutOfMemory`. **No se probará en Linux** (decisión del usuario, 2026-12-13), así que la prueba con cgroup no se hará |
| Escala con los núcleos (curva publicada) | **Sí**, con matices: ver `docs/BENCHMARKS.md`. La codificación Deflate de la salida f32 domina (≈ 76 % del tiempo con 1 hilo) y la CPU es híbrida (4 P + 8 E) |

Además: NDVI sigue **idéntico a NumPy (diferencia 0)** en dos ventanas reales de `S2A_T19HBB_20260226T145224_L2A` (4100×3300 con teselas de salida de 256 sobre teselas de origen de 1024, y 2980×2980 con teselas de borde), y el validador de COG no da errores.

### Decisiones
1. **Reserva por bloque en el coordinador** en vez de esperas dentro de rayon o tokio (§6.2): sin bloqueo mutuo por construcción y sin hilos de cómputo esperando memoria.
2. **Cargas compartidas en la caché** (§6.3). Medido: con grillas desalineadas (origen 1024, salida 256), la primera versión de la caché (insertar al terminar de decodificar) leía **13×** el archivo, porque los bloques vecinos están en vuelo a la vez. Con cargas compartidas registradas en orden desde el coordinador: **1,0×** si la caché alcanza para una fila de teselas.
3. **Sin pool de buffers.** Medido (`allocbench`): un buffer nuevo de 2 MiB cuesta +0,38 ms frente a reutilizarlo con 1 hilo y nada con 15 (el límite es el ancho de banda de memoria). En NDVI eso es < 3 % del tiempo con 1 hilo. El costo grande está en las copias a `f64` de NDVI (16 B/píxel), que desaparecen con la fusión de la Fase 3. Se revisará con las mediciones de la Fase 3.
4. **Coalescencia de `object_store`** (`coalesce_ranges`) en vez de una propia, con la regla replicada solo para calcular el costo (y probada contra la original).
5. **Reintento propio solo para fallos del cuerpo de la respuesta**: `object_store` ya reintenta la petición; reintentar también eso multiplicaría los intentos.
6. **`sysinfo`** para la memoria disponible y el cgroup, en vez de código propio por plataforma (sin `unsafe` propio).

### Deuda técnica pendiente
- Sin pruebas en Linux (decisión del usuario): el cgroup, el disco lleno real y el camino de `Auto` con cgroup no están verificados en Linux.
- `Auto` no ve los límites de un Job Object en Windows (§6.1).
- Orden de los bloques: fila por fila. Con presupuestos chicos (caché menor que una fila de teselas de origen) hay relecturas en los casos desalineados con origen de 1024: 1,9× el archivo con salida de 512 (24–64 MiB) y 3,8× con salida de 256 (16–64 MiB). Un orden por franjas alineadas a las teselas de origen lo reduciría (Fase 3, planificador).
- Compresión de la salida: Deflate nivel 6 con `miniz_oxide` comprime f32 a ≈ 20 MB/s por hilo y domina el tiempo. Opciones con datos en la Fase 6: predictor 3 para flotantes (ya era deuda), backend `zlib-rs` de `flate2`, nivel por defecto.
- Las estadísticas de la caché cuentan bytes nominales de entradas cuya carga falló, hasta la siguiente consulta (no afecta al presupuesto).
- MSRV 1.95 declarada pero no verificada con esa toolchain.
- Disco lleno: solo inyectado a nivel de motor.
- `florast-io/tests/cog.rs` todavía tiene sus propias utilidades; las pruebas nuevas usan `tests/common` (unificar).

## 10 quinquies. Registro de la Fase 3 — grafo y operaciones (2026-12-13)

### Qué se hizo
- `florast-core::graph`: grafo diferido, compilación a programa por filas (fusión y subexpresiones comunes), focales con halo anidado, reducciones fusionadas y conversión de salida (§5.3). Motor: `MapJob::with_halo` y `MapJob::with_scratch` (costo temporal como función de la ventana).
- `florast-core::adapt::Upsample`: banda en una grilla k veces más fina (SCL 20 m → 10 m).
- `florast-ops`:
  - índices: NDVI, NDWI, EVI, NBR;
  - máscaras: SCL, valores, rangos;
  - reclasificación por rangos;
  - focales: pendiente y orientación (Horn), media, mínimo y máximo móviles;
  - reducciones: mediana, media, percentil, mínimo, máximo y conteo, con las definiciones de NumPy.
- Ejemplo `ops_ref` y `tests/reference/compare_ops.py` (comparación contra NumPy/GDAL). Herramienta `fusion` (medición de la fusión).

### Resultados (criterio de la fase: grafo diferido, fusión, focales con halo, reducciones temporales con máscara)

Todo sobre **datos reales leídos por HTTPS** (ventanas de 2048² de Sentinel-2 T19HBB y 1024² del DEM Copernicus GLO-30), comparado con NumPy/GDAL leyendo las mismas ventanas:

| Operación | Referencia | Resultado |
|---|---|---|
| NDVI, NDWI, EVI, NBR (B12 de 20 m ampliada) | NumPy f64 → f32 | **idénticos bit a bit** (4 194 304 píxeles) |
| Reclasificación (u8, nodata 0) | NumPy | **idéntica** |
| **Compuesto de 7 escenas** de verano: NDVI con máscara SCL (3, 8, 9, 10, 0, 1), mediana, media, p25, mínimo, máximo y conteo | `nanmedian`, `nanmean`, `nanpercentile`, `nanmin`, `nanmax` | **6 bandas idénticas bit a bit**, incluida una escena con 94 % sin dato |
| Media, mínimo, máximo móviles (radios 1–3) | NumPy con ventana deslizante | **idénticos** |
| Pendiente y orientación (Horn) | `gdaldem` (GDAL 3.13.3) | máscara idéntica; pendiente: \|dif\| mediana 4·10⁻⁵°, máx. 6·10⁻⁴°; orientación: p99 0,002°, máx. 0,32° en zonas casi planas. **Causa verificada:** `gdaldem` suma la ventana en `float` (f32); FloRast en f64. Horn implementado en NumPy en f64 coincide **bit a bit** con FloRast, y en f32 coincide con `gdaldem` hasta 3·10⁻⁵° |

Además:
- **Pruebas de propiedades** (32 casos): resultado idéntico a una evaluación directa del arreglo completo con cualquier tamaño de ráster y de bloque (incluido 1 píxel), cualquier número de hilos y rásters todo sin dato. El grafo de prueba tiene focales anidados (halo 3) y una reducción. **Se verificó que la prueba detecta errores:** con el halo desactivado, falla.
- Cancelación dentro de un focal de radio 20 sobre bloques de 1024²: **7 ms** en el peor caso; memoria liberada.
- El COG de salida (6 bandas f32, u8, f32) pasa el validador sin errores.

### Decisiones
1. **Programa por filas en vez de un cierre por píxel** (§5.3). La fusión no se mide contra "sin fusión" sino contra la función NDVI escrita a mano de la Fase 1: el grafo **rinde igual** (etapa de mapeo 1,23 s en ambos, 1 hilo, escena completa) y reserva 2–12 MiB menos. Ver `docs/BENCHMARKS.md`. La ganancia de la fusión es poder escribir cualquier expresión sin perder velocidad frente a un kernel escrito a mano, no hacer NDVI más rápido.
2. **f64 en los focales** aunque `gdaldem` use f32: más preciso y la diferencia está explicada y medida.
3. **Definiciones de NumPy** para las reducciones (mediana par = media de las centrales, percentil con interpolación lineal y la misma fórmula `_lerp`), para que la comparación sea exacta.
4. **Halo único** para todas las fuentes (el máximo), más simple; sobra lectura solo en grafos que mezclan fuentes con y sin focal.
5. **Upsample** como adaptador exacto para SCL mientras llega el warp.

### Deuda técnica pendiente
- **Memoria de las reducciones temporales con muchas escenas** (riesgo para la Fase 4). Cada bloque carga a la vez la tesela de origen de cada escena:
  - medido: 107 MiB por bloque de 512² con 7 escenas × 3 bandas (con 64 MiB falla de entrada con un error claro; con 128 MiB funciona, pero un bloque a la vez: 84 s y 1,9× de lectura);
  - con ~30 escenas serían ≈ 460 MiB por bloque;
  - propuesta: cargar las escenas de un bloque una por una, extraer su parte y soltar la tesela (reducción en streaming); para la mediana se guardan solo los valores válidos del bloque.
  - Se diseña junto con la lectura del warp en la Fase 4.
- Estadísticas globales e histogramas (op. 6) y estadísticas zonales (op. 7) no están: necesitan un trabajo de agregación sin ráster de salida. Se harán con los algoritmos de QGIS (Fase 5) o antes si se aprueba.
- Halo por fuente en vez de uno global.
- Pool de buffers: sigue sin hacer falta (los registros son del ancho de una fila).

## 10 sexies. Registro de la Fase 4 — STAC, reproyección y mosaico (2026-12-13)

### Qué se hizo
- `florast-warp` (nuevo):
  - `CrsTransform` sobre `proj-core` 0.13.1 (Rust puro, sin `rayon` ni `geo-types`);
  - `Grid` (p. ej. UTM a 10 m que cubre una región, alineada a la resolución);
  - `Warp`: una fuente vista en otra grilla, con remuestreo vecino más cercano, bilineal o cúbico;
  - `Mosaic`: varias fuentes en la misma grilla; gana la primera con dato.
- `florast-core`: lecturas secuenciales (`sequential_plan`, `Combine`, `Stack`, §6.7). `SourceCtx` gana el presupuesto y `Reservation::absorb`.
- `florast-stac` (nuevo): búsqueda `POST /search` con paginación (enlaces `next`, incluidos los de cuerpo POST), ítems con id, fecha, CRS (`proj:code`/`proj:epsg`) y assets, y agrupación por día solar.
- Herramientas:
  - `warp_ref` (reproyección y mosaico a una grilla explícita) y `tests/reference/compare_warp.py` (contra `gdalwarp`);
  - `emblematic` (el caso emblemático completo, con el pico real del heap medido por un asignador instrumentado);
  - `tests/reference/compare_emblematic.py` (GDAL + NumPy) y `tests/reference/compare_odc.py` (odc-stac).

### Diseño del warp
- **Plan** (coordinador, sin E/S): se transforman al origen puntos del perímetro del bloque de salida (cada 16 px) y se lee solo la ventana de origen que cubren, más el radio del kernel y 2 px de margen. Si el bloque no toca la fuente (huella calculada al crearla), no se lee nada. En el remuestreo, una lectura fuera de la ventana planificada es un error interno, nunca un valor inventado; las pruebas lo vigilan.
- **Posiciones** (pool de cómputo): malla exacta cada 16 px **anclada a la grilla de salida**, con el error medido en el centro de cada celda. Las celdas con error > 0,125 px (el `-et` por defecto de `gdalwarp`) se calculan exactas píxel a píxel. Las posiciones se generan fila a fila (memoria proporcional a la malla, no a los píxeles).
  - Corrección hecha durante la fase: la primera versión anclaba la malla al bloque. La prueba de propiedades lo detectó, porque con vecino más cercano el resultado dependía del tamaño de bloque (una diferencia de 0,1 px cambia el píxel elegido en un empate).
- **Convenciones de GDAL**:
  - centro del píxel en `+0,5`;
  - un píxel de salida cuyo punto cae fuera del ráster de origen queda sin dato. Esto se descubrió comparando: sin la regla, 1 025 píxeles del borde de una escena tenían dato solo en FloRast;
  - bilineal y cúbico (Keys, `a = −0,5`) ignoran vecinos sin dato y renormalizan los pesos; el cúbico pasa a bilineal si le falta un vecino;
  - enteros redondeados al más cercano; un valor válido igual al nodata se desplaza en 1.
- **Velocidad de `proj-core`** (medida): 0,43 µs/punto UTM 19S → 18S y 0,17 µs/punto 4326 → UTM. La malla hace unas 300 transformaciones exactas por bloque de 512², en vez de 262 144.

### Decisión: cliente STAC propio (medida)
- `stac-io` 0.3.6: su `reqwest` con TLS por defecto arrastra `aws-lc-sys` (C). **Descartado:** el núcleo no debe tener C obligatorio.
- `stac` 0.17.7 (solo modelos): unos 158 crates más, para leer unos 8 campos. **Descartado.**
- Cliente propio: unas 300 líneas sobre el `reqwest` que ya estaba (TLS rustls + graviola) y `serde`/`serde_json`, que ya estaban en el árbol. **0 crates nuevos.**
- Propuesta para el ecosistema: que `stac-io` permita elegir el backend TLS; con eso se podría usar.
- Toda la Fase 4 agrega 14 crates externos, todos Rust puro: `proj-core` y sus dependencias (`geographiclib-rs`, `sha2`, …).

### Resultados

**Reproyección contra `gdalwarp -et 0`** (GDAL 3.13.3). Datos: B04 real de Sentinel-2 por HTTPS; grilla de 2048² a 10 m en EPSG:32719.

| Caso | Remuestreo | Iguales | \|dif\| máx. | Máscara |
|---|---|---|---|---|
| Escena de la zona 18 (T18HYG) → zona 19 | vecino | 4 194 297 / 4 194 304 | 51 DN en 7 px | idéntica |
| | bilineal | 99,992 % | **1 DN** | idéntica |
| | cúbico | 99,991 % | **1 DN** | idéntica |
| **Mosaico multizona** T18HYG + T19HBB (borde de escena dentro de la grilla) | vecino | 4 194 300 / 4 194 304 | 251 DN en 4 px | idéntica |
| | bilineal | 99,989 % | **1 DN** | idéntica |
| | cúbico | 99,989 % | **1 DN** | idéntica |

- Los 4–7 píxeles distintos con vecino más cercano son **empates**: el punto cae a 10⁻⁸–3·10⁻⁶ px del borde entre dos píxeles de origen (verificado uno por uno con PROJ). `proj-core` y PROJ difieren en ese orden y eligen píxeles vecinos.
- Las diferencias de 1 DN son de redondeo del valor interpolado.
- Contra `gdalwarp` con su aproximación por defecto (`-et 0,125`) coincide menos (95 % con vecino, 36 % con bilineal), porque las dos aproximaciones son distintas, aunque ambas respetan 0,125 px. FloRast se compara contra la transformación exacta.

**Caso emblemático**: NDVI enmascarado con SCL {0, 1, 3, 8, 9, 10}, mediana del verano 2025-12-01 → 2026-02-28, Earth Search `sentinel-2-c1-l2a`, salida UTM 19S a 10 m en COG Float32.

- **Subregión pequeña que cruza el límite de zonas** (−72,04, −34,52, −71,96, −34,46; 756×689 px):
  - 46 ítems de 4 tiles MGRS (T18HYG, T18HYH, T19HBB, T19HBC), 20 días solares, días con hasta 4 escenas (S2A y S2B con 14 s de diferencia);
  - presupuesto 256 MiB: pico reservado 221 MiB, **pico real del heap 139 MiB**.

| Referencia | Iguales | Máscara |
|---|---|---|
| GDAL (`gdalwarp -et 0`) + NumPy (`nanmedian`) | **520 884 / 520 884 (100 %, bit a bit)** | idéntica |
| **odc-stac** 0.5.3 (rasterio 1.4.4, GDAL 3.10.3), misma GeoBox, `groupby="solar_day"` | **520 884 / 520 884 (100 %, bit a bit)** | idéntica |

- Hallazgo de la comparación con odc-stac. La primera versión daba prioridad en el mosaico del día por id de escena, y difería de odc-stac en el 99,99 % de los píxeles (mediana de \|dif\| ≈ 0,01 de NDVI). Por escena, odc-stac y GDAL coincidían al 100 %. La diferencia era la prioridad dentro del día: S2A y S2B pasan el mismo día con valores distintos, y odc-stac da prioridad a la adquisición más temprana. **Se adoptó esa convención** (hora y luego id), que además es más natural. Con ella, las dos referencias coinciden bit a bit.
- **Subregión mediana que cruza el límite de zonas** (−72,15, −34,65, −71,85, −34,35; 2856×3411 px = 9,7 Mpx, 42 bloques de 512²), presupuesto 256 MiB:
  - 92 ítems, 20 días solares; 276 COG abiertos en 9 s;
  - 21 min en total, limitado por la red: 11,3 GiB leídos en 8 347 pedidos, ≈ 9 MiB/s;
  - pico reservado 256,0 MiB (el presupuesto completo, como se espera con muchos bloques en espera); **pico real del heap 217,5 MiB < 256 MiB**;
  - la etapa de cálculo suma 8,7 s de los 21 min.
  - Antes de las lecturas secuenciales de los mosaicos, este mismo caso **fallaba de entrada** con `OutOfMemory` claro: un bloque costaba 292 MiB porque cada mosaico diario (hasta 8 escenas) cargaba todas sus escenas a la vez.
  - Comparación con odc-stac (misma GeoBox y convención): máscara **idéntica** (9 741 792 píxeles válidos en ambos); **99,478 % idénticos bit a bit**; p99 de \|dif\| = 0; 38 109 píxeles (0,39 %) difieren en más de 10⁻³ y 2 231 en más de 10⁻² (máx. 0,10 de NDVI). La diferencia **no está en FloRast** (ver abajo).
  - Diagnóstico con una región pequeña que la reproduce (−72,04, −34,42, −71,98, −34,38; 566×461 px, 4 tiles MGRS, días con 8 escenas):
    - contra odc-stac: 99,168 % idéntico;
    - contra **GDAL (`gdalwarp -et 0`) + NumPy: 260 901 / 260 902 idénticos**; el único píxel distinto difiere en 4·10⁻⁵ (±1 DN del bilineal);
    - el SCL de cada día con 8 escenas es idéntico entre odc-stac y FloRast, así que el orden de prioridad no es la causa.
  - La diferencia está entre odc-stac y GDAL, en las bandas con remuestreo bilineal. No se siguió investigando dentro de odc-stac: hacía falta descargar las bandas completas.
  - odc-stac cargó el mismo caso en 148 s, sin límite de memoria, contra 21 min de FloRast con 256 MiB. En FloRast, 1 188 s se fueron en esperar memoria: con este presupuesto los bloques avanzan casi de a uno. La comparación justa de velocidad (mismo límite de memoria, misma red) queda para la Fase 6.

### Decisiones
1. **Malla anclada a la grilla de salida**: el resultado no depende del tamaño de bloque ni de los hilos (prueba de propiedades), condición para poder cambiar el tamaño de bloque sin cambiar resultados.
2. **Comparar contra la transformación exacta** (`-et 0`) y no contra la aproximación de `gdalwarp`.
3. **Lecturas secuenciales** para pilas y mosaicos (§6.7): menos memoria a cambio de menos lecturas simultáneas por bloque. El paralelismo de E/S viene de tener varios bloques en vuelo.
4. **Prioridad del mosaico diario: la adquisición más temprana** (convención de odc-stac).
5. **Cliente STAC propio** (ver arriba).

### Deuda técnica pendiente
- **Diferencia del 0,5 % con odc-stac en la región mediana**: FloRast coincide con GDAL + NumPy; la diferencia es de odc-stac frente a GDAL en el bilineal de algunos días. Explicarla dentro de odc-stac queda para la comparación formal de la Fase 6.
- **Velocidad con presupuesto ajustado**: en la región mediana, el 94 % del tiempo de los bloques fue espera de memoria. Hay que medir el costo real por bloque frente al declarado: el pico real del heap fue 217 MiB y el reservado 256 MiB.
- **"Desde Python"**: el criterio de aceptación pide correr el caso emblemático desde Python, pero los bindings son de la Fase 5. Aquí se corrió con el binario `emblematic`, y Python se usó solo para las dos referencias. Propuesta: hacerlo como primera prueba de aceptación de la Fase 5.
- **Región completa de O'Higgins** (296 ítems, ~19 000 × 13 000 px): no se corrió. Con esta red (5–15 MiB/s) leer las teselas de 296 escenas × 3 bandas llevaría horas; nada en el diseño cambia con la escala (el costo por bloque no depende del tamaño de la región).
- Remuestreo con promedio/modo (para bajar de resolución) y transformaciones que no sean EPSG: no se hicieron.
- La espera acotada de §6.7 evita el cuelgue, pero el error a los 30 s sería una mala experiencia; no se observó en ninguna corrida.
- Reducción en streaming "de verdad" (sin guardar los N días del bloque): con `Stack` el bloque guarda N recortes (≈ 0,5 MiB por día y banda en 512²). Con 20–45 días basta; para series de cientos de fechas haría falta.

## 10 septies. Registro de la Fase 5 — Python y QGIS (2026-12-14)

### Qué se hizo
- `florast-core`: `Engine::spawn_prepared` y `Prepare`. La preparación de un trabajo (búsqueda, apertura de fuentes, grafo) corre en el hilo del trabajo, publica su etapa en el progreso y se cancela: `Prepare::block_on` corre la E/S contra el token. `TileCache::drop_unfinished`, que el motor llama cuando un trabajo termina con error o cancelación.
- `florast-stac`:
  - `composite`: el caso emblemático como función de biblioteca, parametrizada por índice (NDVI, NDWI, NBR, EVI), estadístico (mediana, media, mín., máx., conteo, percentil), máscara SCL, nubosidad, zona UTM (automática por defecto) y resolución; omite opcionalmente las escenas que no se pueden abrir;
  - reintentos con espera exponencial en la búsqueda.
- `emblematic` reescrito sobre `composite` (salida idéntica byte a byte).
- `florast-py` (PyO3 0.30.1, abi3 ≥ 3.10): `Engine`, `Job`, `composite`, excepciones tipadas; `florast.isolated` (modo aislado). Wheel con `maturin` (`build_wheel.ps1`), que incluye el trabajador.
- `florast-worker`: trabajador en proceso separado (§5.6).
- `qgis/florast_qgis`: complemento con proveedor de Processing y el algoritmo `florast:composite`.
- Pruebas: `crates/florast-py/tests/{test_api,test_isolated,emblematic}.py` (stdlib, sin pytest, en el Python de QGIS) y `qgis/tests/test_qgis.py` (QGIS con interfaz real: respuesta, cancelación, matar el trabajador, ejecuciones repetidas). Resultados en `STABILITY.md`, Fase 5.

### Resultados (criterio de la fase: pruebas 4, 5, 6, 9 y 10 dentro de QGIS)
- **Caso emblemático desde Python** (deuda de la Fase 4): con 256 MiB, pico reservado 154,5 MiB; salida idéntica píxel a píxel a la del binario.
- **4**: con el mapa moviéndose y clics simulados, atraso del bucle de eventos **p99 3,1–3,4 ms, máx. 7,4 ms** (línea base sin trabajo: p99 3,2 ms).
- **5**: otro hilo de Python, p99 1,0 ms de atraso; dentro de QGIS, cubierta por la 4 en modo en proceso.
- **6**: 12–60 ms desde Python y desde Processing.
- **9**: matar el trabajador o un `abort` nativo: QGIS sigue, error claro, sin archivos, y el algoritmo vuelve a funcionar.
- **10**: 6 + 6 corridas seguidas; memoria de QGIS plana en modo aislado y sin crecimiento sostenido en proceso.
- Solo en **Windows**: el usuario decidió no probar en Linux (2026-12-13). El criterio de la fase pide Windows y Linux; la parte de Linux queda declarada como no hecha.

### Defectos encontrados por las pruebas de esta fase
1. **Cargas abandonadas en la caché tras cancelar**: 12,7 MiB seguían reservados después de cancelar durante los bloques. Eran futuros de carga a medias que la caché guardaba y nadie volvería a sondear. No crecía sin límite, pero contradecía "al cancelar se libera toda la memoria". Corregido con `drop_unfinished`; `leaks.rs` ahora lo verifica antes de vaciar la caché.
2. **Búsqueda STAC sin reintentos**: un corte transitorio hizo fallar una prueba. Ahora hace 4 intentos ante errores de conexión, 429 y 5xx (`tests/retry.rs`).
3. **Ventana de reintentos de lecturas demasiado corta**: 1,5 s. 3 de unas 30 corridas reales fallaron por cortes de S3 a mitad del cuerpo. Se amplió a unos 13 s (6 reintentos desde 0,25 s). En las 12 corridas siguientes, 0 fallos.

### Decisiones
1. **`composite` en `florast-stac`** (que ahora depende de `florast-warp` y `florast-ops`) y no en `florast-py`. Así lo comparten el binario, los bindings y el trabajador sin enlazar PyO3. Alternativa descartada: un crate de fachada nuevo, fuera de la lista de entregables.
2. **Trabajador como crate propio** (`florast-worker`) y no como binario de `florast-py`: un ejecutable en el paquete de una extensión PyO3 complica el enlazado con `python3.dll`. Va dentro de la wheel en `florast/bin/`.
3. **Sin `execute_async()`**: lanzar es una sola llamada que devuelve el `Job` (§5.5).
4. **Pruebas de Python con `unittest`**: el Python de QGIS no trae pytest, y no se instala nada en él.
5. **`skip_failed` por defecto en el complemento** (no en la API): en QGIS, una escena ilegible se informa como aviso en vez de abortar la composición.

### Deuda técnica pendiente
- **Omitir escenas que fallan durante el cálculo**: `skip_failed` cubre las que no se pueden abrir. Si una tesela falla después de todos los reintentos, el trabajo entero falla con un error claro. Hacerlo bien exige omitir el día completo en ese bloque, porque omitir solo una banda mezclaría escenas distintas en el mosaico del día. Queda para la Fase 6.
- Lectura sin copias hacia NumPy (§5.5).
- Algoritmos de QGIS pendientes: índice espectral sobre capas locales, mosaico/reproyección y estadísticas zonales (estas últimas, hechas el 2026-12-15: §10 octies).
- El complemento todavía no incluye la wheel (`ext/`); hoy hay que instalar `florast` aparte. Empaquetado para el repositorio de complementos: Fase 6.
- `metadata.txt` sin correo, repositorio ni tracker: los completa el autor antes de publicar.
- Wheels solo para Windows x64 (las de macOS y Linux necesitan CI: Fase 6).
- Velocidad con presupuesto ajustado (deuda de la Fase 4): sin cambios.

## 10 octies. Parte vectorial — polígonos sin GDAL (2026-12-15)

Objetivo: que FloRast sea una opción completa **sin GDAL** para el trabajo habitual con polígonos sobre rásters (recortar con un polígono y resumir por zona), manteniendo la regla de la memoria acotada.

### Qué se hizo
- `florast-core`: `Prepare::memory_budget()`, para que la preparación reserve en el presupuesto lo que queda en memoria todo el trabajo (geometrías).
- `florast-vector` (nuevo, Rust puro, sin dependencias de C):
  - `Layer`: GeoJSON (`FeatureCollection`/`Feature`; `Polygon`, `MultiPolygon`, `GeometryCollection`; geometría nula) leído en streaming: cada posición se convierte a `(f64, f64)` al vuelo, sin árbol JSON genérico. CRS: WGS 84 (RFC 7946) o el miembro `crs` de 2008 con código EPSG (el que escribe QGIS). Puntos y líneas son un error claro.
  - `PixelShapes`: vértices transformados al CRS del ráster con `proj-core` y a píxeles con la inversa de la georreferencia; rasterizado por bloque y por fila (lista de lados activos), regla del centro del píxel con los **empates de `gdal_rasterize`** (`[arriba, abajo)` en filas, `(izquierda, derecha]` en columnas), par-impar entre anillos.
  - `PolygonMask`: fuente de bloques `u8` (1 dentro), sin E/S; costo = 1 byte por píxel + memoria de trabajo del rasterizado.
  - `zonal`: estadísticas por polígono (conteo, suma compensada de Neumaier, media y M2 de Welford, mín., máx., desviación poblacional) como un `MapJob` normal cuyo destino es `ZonalSink`. El "codificador" resume cada bloque en parciales; el destino los combina **en orden de bloque** (fórmula de Chan), así el resultado no depende de los hilos. Solo se lee la ventana del ráster que cubren los polígonos (alineada a sus teselas). Salida: CSV atómico (temporal + renombrado) con `fid`, `id`, atributos y `_count`, `_sum`, `_mean`, `_min`, `_max`, `_stdev`.
- `florast-stac::composite`: parámetro `aoi` (GeoJSON). La región es la envolvente del polígono y la salida queda sin dato fuera de él (máscara en el grafo, fusionada con el resto).
- Python: `florast.composite(aoi=...)` (con `bbox` o `aoi`), `florast.zonal_stats(...)`, `florast.read_zonal_csv(...)`, `florast.isolated.zonal_stats(...)`; `Job.report()` según el tipo de trabajo. Trabajador: operación `"zonal"` y `aoi` en `"composite"`.
- QGIS: algoritmo **FloRast → Estadísticas zonales (memoria acotada)** (`florast:zonalstats`, salida: copia de la capa con los campos agregados) y parámetro opcional **Región (polígonos)** en la composición. El complemento escribe la capa como GeoJSON en su CRS si tiene código EPSG (sin reproyectar), y si no, en EPSG:4326.

### Memoria
- Los datos vectoriales (lados en píxeles, atributos y un acumulador por elemento) se **reservan en el presupuesto** antes de empezar y la reserva dura todo el trabajo. Tope: **¼ del límite** (`VECTOR_BUDGET_FRACTION`), para dejar el resto a los bloques. Antes de leer el GeoJSON se comprueba que el archivo no pase ese cuarto: un archivo demasiado grande es un `OutOfMemory` con un mensaje claro, sin leerlo.
- Los anillos originales se sueltan apenas se transforman a píxeles.

### Resultados (`STABILITY.md`, "Parte vectorial")
- `cargo test -p florast-vector`: 14/14, incluida una prueba de propiedades (64 polígonos aleatorios, también autointersectados, con particiones de bloque arbitrarias) contra la prueba directa del centro de cada píxel.
- Frente a **GDAL + NumPy** (`gdal.RasterizeLayer` por polígono): 301/301 polígonos idénticos (conteo exacto, error relativo ≤ 1,6·10⁻¹⁴), con los polígonos en UTM y en lon/lat.
- Frente a **QGIS** (`QgsZonalStatistics` y `native:zonalstatisticsfb`): idéntico en los 294 polígonos válidos, en modo aislado y en proceso. El único distinto (de 301) es un polígono inválido (autointersectado): ahí GEOS y la regla par-impar de GDAL difieren, y FloRast coincide con GDAL.
- Recorte por polígono en una composición real (enero de 2026, 280×229 px): grilla idéntica a la versión rectángulo, píxeles de adentro idénticos, todo lo de afuera sin dato, máscara idéntica a `gdal_rasterize`.

### Decisiones
1. **GeoJSON como único formato vectorial.** Lo escribe cualquier SIG y se lee en Rust puro. GeoPackage exigiría SQLite (C) y el shapefile, varios archivos y codificaciones. En QGIS el complemento convierte cualquier capa a GeoJSON, así que el usuario no lo nota.
2. **Regla del centro del píxel con los empates de GDAL**, y no los de GEOS (QGIS): en polígonos válidos dan lo mismo, y así FloRast es reproducible contra `gdal_rasterize`.
3. **Sin mediana ni percentiles por zona**: exigen guardar todos los valores de cada zona, sin cota de memoria. Lo que se entrega se combina en una pasada con memoria constante por zona.
4. **Estadísticas en unidades físicas**: se aplican la escala y el desplazamiento de la banda (como el resto de FloRast). QGIS usa los valores crudos; en rásters con escala, los números difieren por ese factor.
5. **Polígonos que se solapan** cuentan cada uno por su lado (como QGIS), porque cada polígono se rasteriza por separado.

### Deuda técnica pendiente
- Índice espacial de polígonos por bloque: hoy cada bloque recorre las envolventes de todos los elementos (O(elementos) por bloque; con 10⁵ polígonos y miles de bloques empieza a notarse).
- En la composición con `aoi`, los bloques que quedan enteros fuera del polígono igual se leen y calculan (después se enmascaran).
- El pico de memoria del análisis del GeoJSON no se reserva (está acotado por el tope de ¼ del límite sobre el tamaño del archivo).
- Sin escritura vectorial propia: el resultado es un CSV (en QGIS, una capa).
- Desde Python y QGIS solo están la composición y las estadísticas zonales; las demás operaciones (focales, reclasificación, álgebra sobre rásters locales) solo existen en la API de Rust.

## 10 nonies. Lecturas repetidas, región grande y JPEG (2026-12-15)

Pedido del usuario: la prueba grande (máximo una hora) y que el PDF la muestre; antes, reducir las
descargas repetidas. Después, probar ortomosaicos de dron.

### Qué se hizo
- **Contadores en la caché de teselas**: cargas y teselas distintas (`CacheStats::loads` y
  `distinct`; en Python `Engine.cache_stats`). Miden cuántas veces se descargó cada tesela. Las
  claves vistas ocupan 16 B por tesela (≈ 0,25 MiB en la región grande), fuera del presupuesto.
- **Orden de despacho por franjas** (`ChunkGrid::strip_order`, dos filas de bloques recorridas
  columna por columna). Los bloques se siguen **escribiendo** en orden fila-mayor; los de la fila
  de abajo esperan con su salida codificada. Para que eso no trabe el trabajo: se usa solo si una
  fila de bloques codificados cabe en ⅛ del límite y el primer bloque cuesta ≤ ½ del límite, y en
  ese modo cada bloque debe caber junto a esa espera (si no, error claro). `EngineOptions::strip_order`
  lo desactiva.
- **JPEG** (ortomosaicos de dron): decodificador `jpeg-decoder` 0.3.2 (Rust puro, MIT/Apache, ya
  en el árbol por `async-tiff`), con tope de salida, tablas compartidas (`JPEGTables`) y YCbCr
  convertido a RGB como hace GDAL. Solo JPEG de 8 bits.
- **Compresión no soportada**: se rechaza al abrir con un mensaje claro.
- **Perfiles en Python** (pedido del usuario: elegir memoria y velocidad con código simple):
  `Engine(profile="ahorro" | "equilibrado" | "rapido")`. Ahorro = 256 MiB y 2 hilos; equilibrado
  (por defecto) = memoria automática, núcleos − 1, caché 25 %; rápido = memoria automática y
  caché 50 %. `memory_mib`, `threads` y `cache_fraction` explícitos mandan sobre el perfil.

### Resultados
Ver `BENCHMARKS.md` ("Lecturas repetidas y región grande", "Ortomosaico de dron") y
`STABILITY.md` ("Región grande y JPEG").

### Decisiones
1. **La palanca es la memoria de la caché, no el orden**: con 1 GiB y 50 % de caché, 1,02 lecturas
   por tesela (antes 4,04). El orden por franjas queda porque no cuesta nada medible y evita
   guardar una fila entera de teselas en regiones anchas.
2. **No se cambió el valor por defecto de la caché (25 %)**: en trabajos locales y limitados por
   CPU, una caché más grande reduce los bloques en vuelo (solo se le pide memoria cuando no hay
   ninguno). No se midió; para datos en la nube se recomienda `cache_fraction=0.5`.
3. **`jpeg-decoder` y no `zune-jpeg`**: frente a GDAL, 92,5 % frente a 85,3 % de valores idénticos.

### Deuda técnica
- Región grande: 2,83 lecturas por tesela con 1 GiB. Opciones: caché de bytes comprimidos (≈ la
  mitad de memoria por tesela), o franjas más altas cuando sobra memoria.
- ~~GeoTIFF por franjas~~: resuelto el 2026-12-18 (§10 decies).
- Igualdad bit a bit con GDAL en JPEG: exigiría imitar el IDCT y el remuestreo de croma de libjpeg.
- Valor por defecto de la caché según el tipo de trabajo (nube o local), con medición.

## 10 decies. Mosaico de archivos y LiDAR (2026-12-18)

Pedido del usuario: asegurar que la librería arme mosaicos controlando la memoria, y agregar LiDAR.
Alcance: librería (Rust y Python), sin complemento de QGIS.

### Mosaico (`florast_warp::merge`, `florast.mosaic`)
- `Mosaic` ya leía sus fuentes una a una, pero solo servía dentro de la composición STAC: exigía una
  misma grilla y no estaba en Python. `merge` abre los archivos, calcula la grilla (la del primero
  extendida, para copiar exacto lo que calza) y pone un `Warp` por archivo.
- `BlockSource::may_touch`: cada bloque descarta las fuentes que no lo tocan, sin planificarlas.
- `WarpOptions`: sin dato de salida distinto del de la fuente, y canal alfa. Sin esto, una imagen sin
  nodata o RGBA tapaba a sus vecinas con su borde.
- Con varias bandas, "gana la primera" se decide por píxel completo, no por banda: antes, un píxel RGB
  con una banda en 0 tomaba esa banda de otra imagen.
- Las cabeceras de los archivos se reservan en el presupuesto: es lo único que crece con su número.
- `CogWriter` escribe `SCALE`/`OFFSET` (antes se perdían).

### Tiles de dron (GeoTIFF por franjas y JPEG con alfa)
- Cada franja se lee como una tesela del ancho de la imagen (`strips_to_tiles`, en la copia de
  `async-tiff`). La caché y el cálculo de memoria no cambian. La última franja es más corta.
- Una imagen sin comprimir en una sola franja se divide en lecturas de 64 filas. Una franja comprimida
  no se puede dividir: con más de 32 MiB se rechaza al abrir, porque varios bloques a la vez se quitaban
  la memoria y el trabajo fallaba tras 30 s de espera.
- JPEG RGBA fallaba con "archivo corrupto", y JPEG de 3 bandas no RGB habría salido desordenado:
  `jpeg-decoder` sin conversión de color no intercala las bandas.
- Donde se traslapan bordes semitransparentes, `gdalwarp` mezcla las dos imágenes; FloRast deja la
  primera.

### LiDAR (`florast-lidar`, `florast.lidar_to_raster`)
- Los puntos vienen en cualquier orden y la salida se escribe por bloques. Alternativas: (a) la grilla
  completa en memoria: depende del tamaño de la salida; (b) releer la nube por franjas: descomprime LAZ
  varias veces; (c) **índice temporal en disco**, elegida: una pasada, escritura secuencial, 8 bytes por
  punto (celda dentro del bloque y valor `f32`), agrupados por bloque en un buffer fijo.
- El buffer es 1/8 del límite (256 KiB a 32 MiB); el lote de lectura, 1/32 (hasta 1 MiB: es lo que
  tarda en notarse una cancelación). La lista de tramos también se reserva.
- `las` 0.11 + `laz` 0.14 (Rust puro). Sin `laz-parallel`, que usaría el pool global de rayon.
- Las cabeceras variables (VLR/EVLR) se miden antes de abrir el archivo, para no cargar una que no cabe.
- Límite entre celdas: el punto va a la derecha y abajo (convención de píxel de GDAL). PDAL lo pone
  arriba, porque cuenta las filas desde abajo.

### Deuda técnica
- La lectura de LAZ usa un hilo. Se puede leer un archivo por hilo, con un índice por cada uno.
- El modo aislado no incluye estas dos operaciones.
- Máscaras internas de GeoTIFF en el mosaico (hoy solo se avisa).
- GeoTIFF con las bandas por separado (*planar*).
- Relleno de huecos en modelos de terreno; lectura parcial de COPC por región.
- La primera reproyección del proceso carga la tabla EPSG de `proj-core` (≈ 4 MiB, una vez), fuera del
  presupuesto: entra en el margen documentado.

## 10 undecies. Superresolución de Sentinel-2 (2026-12-19)

Crate `florast-sr`, `florast.super_resolve` en Python.

**Modelo.** SEN2SRLite (ESA OpenSR), pesos CC0-1.0, compatibles con MIT. Se descartó DSen2: su código es
GPL-3.0. En los pesos publicados todos los bloques de atención reciben la misma entrada y la salida usa solo el
primero y el último (lo dice el propio código de SEN2SR): se guardan esos dos, con las convoluciones de
entrenamiento fusionadas (`tools/sr-weights/convert.py`). Quedan 53 560 y 42 270 parámetros.

**Inferencia.** Rust puro, sin ONNX Runtime ni PyTorch (traen C++ y no respetan el presupuesto). Cada fila de
una convolución es un producto de matrices con `matrixmultiply`, que ya venía con `ndarray`.

**Memoria.** `SuperResolved` es una fuente de bloques: declara el costo de cada bloque y el motor lo reserva
antes de lanzarlo. La red corre por recortes de 96 × 96 píxeles, así que sus mapas internos no dependen del
bloque.

**Sin costuras.** Las convoluciones no usan relleno: cada bloque lee exactamente lo que influye en él (6
píxeles de la red, 2 de la corrección y 8 para rellenar los sin dato). El resultado no depende del tamaño de
bloque ni del recorte (±1 por redondeo).

**Coherencia con el dato.** SEN2SR impone las frecuencias bajas con una FFT sobre recortes fijos, que haría
depender el resultado del recorte. Aquí el promedio de los píxeles finos de cada píxel original se iguala a su
valor: es local, exacto y fácil de explicar. Por eso **la salida no es idéntica a la de SEN2SR**, y no se comparó
con su versión en PyTorch.

**Índices (2026-12-20).** `index` aplica la fórmula a las bandas ya afinadas: `SuperResolved` es la fuente de un
grafo (`map_job`), así que no hay archivo intermedio y la memoria se reserva igual. No se afina un índice ya
calculado: las redes se entrenaron con reflectancias. Las reflectancias negativas valen 0 antes de la fórmula,
para que una diferencia normalizada quede entre −1 y 1. Las fórmulas son las de `SpectralIndex`, compartidas con
`composite`, que por eso acepta también los seis índices nuevos.

**5 m y redes propias (2026-12-20).** La tercera red de SEN2SR (bandas de 20 m a 2,5 m) se probó en un prototipo
y se descartó: su NBR tenía más error que la red de 10 m ampliada. Se reentrenó en cambio (`tools/sr-weights/
train.py`, PyTorch en CPU, solo para entrenar) con 32 escenas reales de Sentinel-2 de cuatro continentes y 4 de
control, empeoradas por promedio (protocolo de Wald). La pérdida suma el error de las bandas y el de los índices,
sin agua ni sombras, y la coherencia con el dato va dentro del entrenamiento. Tres redes de la misma arquitectura:
`rgbn_x2` (10 → 5 m, desde la de 2,5 m promediando sus subpíxeles), `rswir_x2` (20 → 10 m, reemplaza a la de
SEN2SR) y `rswir_x4` (20 → 5 m en un paso; ganó a la cadena 20 → 10 → 5 m). A 5 m, `AllBands5m` junta las dos
redes de 5 m con `sequential_plan`, una después de la otra, para no sumar su memoria. El resultado de Rust coincide
con el del prototipo (diferencia de 4·10⁻⁷).

**Pendiente:** 2,5 m para las bandas de 20 m (SEN2SR publica esa tercera red), modo aislado y enmascarar nubes.

## 10 duodecies. GeoIA — Fase 0: investigación y decisión (2026-12-20)

Objetivo (ver `prompt_florast_geoia.md`): segmentación, detección y entrenamiento en Rust, por teselas y con memoria
acotada, para que otros etiqueten y entrenen con sus datos; con modelos preentrenados que sirvan sin etiquetar.
Condición: **no se corre nada pesado en el PC del usuario** (8 GB); la verificación pesada va a CI en Windows.
Esta fase solo consultó crates.io, Hugging Face y Zenodo; **no se compiló ni se probó nada** todavía.

### Frameworks (crates.io, consultado el 2026-12-20)

| Crate | Versión | Licencia | Entrena | Rust puro en CPU | Observación |
|---|---|---|---|---|---|
| burn | 0.22.1 | MIT/Apache-2.0 | Sí (`autodiff`, `burn-train`, `burn-optim`) | Sí: `burn-ndarray` usa `ndarray ^0.17.2` (el mismo que FloRast) y `matrixmultiply`; BLAS solo como feature opcional | MSRV 1.95 = la de FloRast. `burn-store` lee safetensors y `.pt` de PyTorch. GPU opcional con `wgpu`. |
| candle | 0.11.1 | MIT/Apache-2.0 | Parcial (autograd básico, sin bucle de entrenamiento) | Sí (`gemm`) | `candle-core` arrastra `tokenizers` y `zip`; pensado para LLM. |
| tract-onnx | 0.23.12 | MIT/Apache-2.0 | No | Sí | Solo inferencia ONNX. |
| ort | 2.x (rc) | MIT/Apache-2.0 | No | **No** (ONNX Runtime, C++) | Rompe la regla de "sin C". Descartado. |

**Propuesta: burn 0.22.1** con `default-features = false` y solo `std`, `ndarray`, `autodiff`, `train` (sin TUI),
`store` (safetensors). Es el único que permite entrenar en Rust puro en CPU, comparte `ndarray` con el motor y
coincide en MSRV. `wgpu` queda como feature opcional `gpu`, apagada por defecto. **Pendiente de aprobación.**
Riesgo conocido: burn compila lento y usa bastante RAM al compilar → en local solo `cargo check -p florast-ml`;
la compilación completa va en CI.

### Modelos preentrenados verificados

- **DeepForest tree** (`weecology/deepforest-tree`, Hugging Face): licencia **MIT**, `model.safetensors` de 123 MiB.
  Es un RetinaNet ResNet-50 FPN (torchvision) entrenado con ortofotos RGB de 10 cm de NEON (EE. UU.). Una clase:
  "Tree". Sirve para **detectar copas sin etiquetar nada** y como punto de partida para ajustar con pinos locales.
  Advertencia honesta: entrenado en bosques de EE. UU.; en plantaciones de pino chilenas puede fallar sin ajuste.
- Ultralytics YOLO: AGPL-3.0 → **no se usa**.

### Datasets etiquetados por terceros (para CI; el usuario no etiqueta)

- **Subconjunto de NeonTreeEvaluation con delineaciones manuales** (Zenodo 15420565): CC-BY-4.0, **11 MiB**,
  18 imágenes de 12 bosques, 592 árboles, con cajas y polígonos. Ideal para CI (detección y copas).
  El dataset original (Zenodo 4770593, 3,6 GiB) figura como "other-open": **falta verificar** su licencia exacta.
- **California Burned Areas** (`DarthReca/california_burned_areas`, Hugging Face): CDLA-Permissive-2.0, Sentinel-2
  con máscaras de área quemada → caso C. **Falta** revisar su tamaño y usar solo un subconjunto pequeño.
- Maleza (caso B): Zenodo 15229621 (CC-BY-4.0) trae solo el ortomosaico de 1,1 GiB, **sin etiquetas** visibles →
  no sirve. Otros candidatos CC-BY-4.0: *Soybean Canopy Segmentation* (Zenodo 22233849, 267 MiB) y *CamelinaWeed*
  (Zenodo 20148697, 64 GiB, demasiado grande). **Falta** elegir uno con etiquetas y tamaño razonable.

### Diseño propuesto

- **Crate nuevo `florast-ml`** con módulos:
  - `data`: chips desde raster + GeoJSON (máscaras con `PixelShapes`, cajas desde polígonos o puntos), lectores de
    COCO y YOLO-txt, división espacial por bloques y aumentos;
  - `tile`: teselas con solape. En segmentación se mezclan con una ventana coseno; en detección, NMS global y
    descarte de cajas cortadas en el borde. Orden de bloques sin efecto en el resultado;
  - `models`: U-Net con encoder ResNet-18/34 (segmentación) y RetinaNet (detección, compatible con los pesos de
    DeepForest);
  - `train`: entrenamiento en streaming con la caché del motor, checkpoints reanudables, cancelación y progreso;
  - `export`: máscara a COG, detecciones a GeoJSON y pre-etiquetas a GeoJSON para corregir en QGIS.
- **Memoria:** el tamaño de lote y de tesela se derivan de la `Reservation`, con una estimación de activaciones
  por modelo (calibrada en CI). Si no cabe, error claro.
- **Python:** `florast.ml` detrás de una feature de `florast-py`, para que la wheel no crezca sin necesidad.
  Los pesos de DeepForest (123 MiB) **no van dentro de la wheel**: se descargan una vez con verificación SHA-256.

### CI propuesta (pendiente de aprobación; aún no se creó ningún archivo)

`.github/workflows/geoia.yml` en un runner `windows-latest` (gratis en repos públicos, 4 vCPU, 16 GB, no es Linux):

```yaml
name: geoia
on: { push: { branches: [main] }, pull_request: {}, workflow_dispatch: {} }
jobs:
  test:
    runs-on: windows-latest
    timeout-minutes: 90
    steps:
      - uses: actions/checkout@v4
      - uses: dtolnay/rust-toolchain@1.95
        with: { components: clippy }
      - uses: Swatinem/rust-cache@v2
      - run: cargo clippy -p florast-ml --all-targets -- -D warnings
      - run: cargo test -p florast-ml
      # Más adelante: comparación contra PyTorch (DeepForest) y entrenamiento corto de humo
      # sobre el subconjunto NEON de 11 MiB, con el pico de memoria registrado como artefacto.
```

### Decisiones del usuario (2026-12-21)

1. **burn 0.22.1 aprobado** como framework. Entra en la Fase 2 (la Fase 1 no lo necesita).
2. **Workflow de CI aprobado**: `.github/workflows/geoia.yml` (Windows, ver arriba).
3. **Caso B (maleza): por ahora solo con datos sintéticos**, hasta encontrar un dataset abierto, etiquetado y pequeño.

## 10 terdecies. GeoIA — Fase 1: datos (2026-12-21)

Crate nuevo `crates/florast-ml` (sin burn todavía: la Fase 1 no lo necesita y así no se compila en el PC).

- `ChipGrid`: chips cuadrados de `size` px cada `stride` px; la última fila y columna se pegan al borde, así que
  todos los chips son del mismo tamaño y cubren el ráster entero. Orden fijo por filas.
- `SpatialSplit`: bloques de `block` px sorteados enteros a train/val/test (SplitMix64 con semilla). Un chip va
  a la división de su bloque solo si cabe entero en él; si cruza un borde se descarta. Así **dos chips de
  distinta división nunca comparten un píxel**.
- `Labels`: polígonos GeoJSON con su clase (atributo elegido; orden de clases fijo o alfabético; hasta 255). Máscara
  `u8` con el rasterizador de `florast-vector` (regla del centro, como `gdal_rasterize`; gana el polígono que va
  después). Cajas = píxeles del polígono recortados al chip; se descartan si queda visible menos de `min_visible`.
- `D4`: los 8 giros/espejos, sin interpolar, aplicados igual a imagen, máscara y cajas; sorteo determinista por
  (semilla, época, índice del chip).
- `read_chip`: lee un chip de cualquier `BlockSource` (COG local o remoto, mosaico, stack…) reservando antes la
  imagen `f32`, la carga y el bloque decodificado en el presupuesto del motor. Si no cabe → `OutOfMemory` sin leer.
  Nodata → NaN.
- `plan_dataset`: lista de chips (índice, ventana, división, si tiene etiqueta) sin leer píxeles; conserva una
  fracción determinista de chips sin etiqueta para que el modelo vea fondo.

**Pruebas (en el PC, sintéticas, 0,03 s):** 15 pruebas unitarias en verde y `cargo clippy -p florast-ml
--all-targets -D warnings` limpio. Verifican: cobertura total de la grilla; que chips de distinta división no se
tocan; proporciones del sorteo (±2 % en 10 000 bloques); máscara y cajas contra píxeles conocidos; cajas cortadas;
que las cajas transformadas coinciden píxel a píxel con la máscara transformada en las 8 transformaciones; que el
chip queda reservado mientras vive, el pico no pasa de imagen + carga + bloque, y que un chip que no cabe falla sin
dejar memoria reservada.

**No verificado todavía:** pico real (RSS) con datos reales; eso va en CI cuando haya un caso con el subconjunto NEON.

**Deuda:** etiquetas de **puntos** (un árbol marcado con un punto → caja de tamaño fijo; `florast-vector::Layer`
hoy solo lee polígonos); lectores COCO y YOLO-txt; aumentos radiométricos (brillo, contraste, ruido);
exportar chips a disco; bindings Python (Fase 5).

## 10 quattuordecies. GeoIA — Fase 2: inferencia de segmentación (2026-12-21, en curso)

- **burn 0.22.1 con backend Flex**, no `ndarray`: al leer el código de burn 0.22.1 se vio que `burn-ndarray` está
  marcado como obsoleto ("Use burn-flex for pure-Rust CPU execution"). Flex también es Rust puro (gemm + macerator,
  sin C; verificado con `cargo tree`). Features: `std`, `flex`, `simd`, `store`, `safetensors`; **sin `rayon`**, para
  que el paralelismo lo controle el motor por bloques. burn va detrás de la feature `nn` de `florast-ml`
  (apagada por defecto): los datos de la Fase 1 compilan sin burn. Comprobar que burn compila en el PC tomó
  más de 10 minutos la primera vez → en local solo `cargo clippy`; compilar y probar con burn queda para la CI.
- **`Segmentation`** (sin burn, cualquier `Segmenter`): teselas globales de `tile` px que empiezan `overlap/2`
  antes del borde, ventana de Hann (seno², mínimo 1e-4), suma en orden fijo → **idéntico bit a bit para cualquier
  partición en bloques** (prueba con bloques 37×29, 8×8, 13×5, 1×29 y 37×1, en orden normal e inverso). Sin dato
  en todas las bandas → 255 (clases) o NaN (probabilidades); dentro de la red, sin dato → 0 tras normalizar.
  Cada bloque declara su memoria: la ventana de entrada, los acumuladores, la salida y `scratch_bytes` del modelo.
- **`UNetModel`** (feature `nn`): U-Net con `enc.l`/`dec.l`/`head`, BatchNorm, max-pool 2×2 y ampliación exacta por
  repetición 2×2 (evita diferencias de interpolación entre bibliotecas). Carga `state_dict()` de PyTorch en
  safetensors con `PyTorchToBurnAdapter`; si falta un tensor → error.
- **`ModelInfo`**: arquitectura, bandas, media/desviación, clases, tamaño de píxel y tesela, guardados en
  `__metadata__.florast` del propio safetensors (se lee solo la cabecera).
- **`prepare_segment`**: COG de entrada → COG de salida con el motor; reserva 2× el tamaño de los pesos.
- **Referencia PyTorch**: `tools/ml-ref/unet.py` (misma red, mismos nombres) y `make_ref.py` (semilla 0, BatchNorm con
  estadísticas no triviales, entrada 3×64×96). Pruebas `tests/torch_ref.rs` (tolerancia: diferencia máxima < 1e-4) y
  `tests/segment_cog.rs` (COG de punta a punta, idéntico a la lectura directa; imprime el pico del presupuesto).
  Solo corren en CI (`FLORAST_ML_REF`).

**Pruebas en el PC:** 21 pruebas sin burn en verde (0,23 s); `clippy -D warnings` limpio con y sin `nn`.
**CI (ae659e1, windows-latest, Rust 1.95, PyTorch CPU):** todo en verde, incluidas la comparación con PyTorch
(diferencia máxima < 1e-4) y el COG de punta a punta (idéntico a la lectura directa, motor con 256 MiB). Valores
(CI de 3a4fbd9, leídos de las anotaciones): **diferencia máxima con PyTorch 8,9·10⁻⁸, media 1,1·10⁻⁸, 0 de 6144
píxeles con otra clase**; COG de 200×150 en 1 bloque, 0,32 s, pico del presupuesto 12,8 MiB de 256 MiB.
**Sin medir:** la cota `scratch_bytes` (factor 10 por nivel).

## 10 quindecies. GeoIA — Fase 3: entrenamiento de segmentación (2026-12-21, en curso)

- **`train`** (feature `nn`): bucle propio con autodiff de burn (`Device::flex().autodiff()`) y Adam de
  `burn-optim`; sin `burn-train` (trae interfaz de terminal y su propio manejo de datos). Entropía cruzada por
  píxel con pesos por clase; píxeles `IGNORE` (255) no cuentan. Orden por época con barajado determinista
  (semilla, época); aumentos D4 por (semilla, época, chip). Cancelación entre lotes. `on_epoch` recibe informe
  y modelo: ahí se guardan los puntos de control (escritura a temporal + renombrar).
- **Memoria:** `train_bytes` = 4 copias de los parámetros (pesos, gradiente, dos momentos de Adam) + 3 × la
  memoria de inferencia por muestra del lote; se reserva en el presupuesto antes de empezar y, si no cabe, el
  error dice el lote máximo que sí cabe (`max_batch`). **Cota no medida todavía.**
- **`ChipSamples`**: muestras desde rásteres reales (cualquier `BlockSource`) + `Labels`, leídas chip a chip con
  `read_chip` dentro de un presupuesto; sin dato → `IGNORE`.
- **`Confusion` / `ClassMetrics`** (sin burn): IoU, F1, precisión, exhaustividad y exactitud.
- **`UNetModel::save_safetensors`**: pesos con nombres de PyTorch (`BurnToPyTorchAdapter`) + metadatos FloRast.
- **Ejemplo `train_segmenter`**: entrena con una configuración JSON, evalúa cada imagen de prueba completa
  (segmentada por teselas a COG con `prepare_segment`) y compara con una línea base sin entrenamiento
  (ExG + Otsu). Registra el pico del presupuesto y el RSS (muestreado por época).
- **Caso real (prueba 04 de `FloRast_pruebas`)**: subconjunto NEON con copas a mano (Zenodo 15420565,
  CC-BY-4.0, 11 MiB), prueba en bosques no vistos (TEAK, DSNY, BART), validación OSBS. Corre en GitHub Actions
  de ese repositorio, que sube solo los resultados. Hallazgo al preparar los datos: en BART, BONA_005 y SERC las
  copas se guardaron en UTM 11 (40–60° fuera de su meridiano) y en ABBY_076 en grados; se reproyectan con pyproj
  al CRS de la imagen. Verificado después: `proj-core` da lo mismo que PROJ 9.5.1 en esos puntos reales (peor
  diferencia 3·10⁻⁹ m, prueba `florast-warp/tests/utm_far.rs`), así que FloRast también los habría ubicado bien.

**Pruebas en el PC:** solo `clippy` (limpio). **CI (3a4fbd9):** en verde, incluida la prueba unitaria de
entrenamiento (la red aprende una regla simple, >95 % de exactitud, y un presupuesto de 1 KiB da `OutOfMemory`
sin dejar memoria reservada). Caso real (prueba 04, FloRast_pruebas 330da5d): 40 épocas en 61 min
(4 vCPU, ~91 s/época); en 3 bosques no vistos **IoU de copa 0,45 (U-Net) frente a 0,42 (ExG + Otsu)**, precisión
0,84 vs 0,60, exhaustividad 0,50 vs 0,59; gana en BART y DSNY_002, pierde en DSNY_025, ambos fallan en TEAK
(coníferas con sombra). Presupuesto reservado 469 MiB; el RSS muestreado al final de época (49 MiB) no capta el
pico → falta medir el pico real.

**Deuda:** el punto de control guarda el modelo pero no el estado de Adam (reanudar reinicia los momentos);
sin descenso de la tasa de aprendizaje; el RSS se muestrea por época (no es el pico exacto).

## 10 sedecies. GeoIA — Fase 4: detección (investigación, 2026-12-21)

Solo lectura de cabeceras y de código público; nada compilado.

- **Pesos DeepForest** (`weecology/deepforest-tree`, Hugging Face, licencia MIT; código DeepForest MIT,
  © 2019 Ben Weinstein): `model.safetensors` sin `__metadata__`, 301 tensores F32 (cabecera de 33 216 bytes
  leída con una petición por rango). Es la `RetinaNet` de torchvision: `model.backbone.body` (ResNet-50 con
  BatchNorm congelado), `model.backbone.fpn` (`inner_blocks` 512/1024/2048 → 256, `layer_blocks` 3×3,
  `extra_blocks.p6/p7` desde P5 de 256 canales) y `model.head` (4 conv 3×3 + `cls_logits` [9, 256, 3, 3] y
  `bbox_reg` [36, 256, 3, 3]): 9 anchors por posición, 1 clase ("Tree").
- **Código DeepForest** (`models/retinanet.py`): `RetinaNet(backbone=retinanet_resnet50_fpn(...).backbone,
  num_classes, score_thresh, nms_thresh, detections_per_img, topk_candidates)`; no cambia `min_size`, `max_size`,
  `image_mean`, `image_std` ni anchors → valen los de torchvision (por verificar en su código). `predict_tile`:
  parches de 400 px, solape 0,05, unión entre parches con NMS IoU 0,15.
- **Pendiente de verificar antes de implementar:** el escalado de entrada (¿/255?) y el orden de canales (el
  docstring de `predict_tile` dice BGR, `predict_image` usa RGB); el redimensionado interno de torchvision
  (`min_size=800` agranda un parche de 400 px al doble); los anchors por defecto. Plan: la referencia de CI corre
  DeepForest real en PyTorch y se compara caja a caja con la versión en burn.

## 11. Próximos pasos

1. Confirmación del cierre de la Fase 5 y de la parte vectorial.
2. Exponer en Python y QGIS el álgebra, las focales y la reclasificación sobre rásters locales (para cubrir más casos sin GDAL).
3. Fase 6 — Benchmarks y publicación: comparación formal (incluida la diferencia del 0,5 % con odc-stac y la velocidad con presupuesto ajustado), README, guía de uso para QGIS, CHANGELOG, CI y empaquetado (wheels, complemento con la wheel incluida).

## Fuentes

- PyQGIS Developer Cookbook, *Tasks – doing heavy work in the background*: https://docs.qgis.org/3.44/en/docs/pyqgis_developer_cookbook/tasks.html
- QGIS bug #20711 (tareas creadas dentro de funciones): https://trac.qgis.org/issues/20711.pdf
- QGIS bug #21376 (script de Processing que cierra QGIS; `FlagNoThreading`): https://issues.qgis.org/issues/21376
- QGIS bug #19554 (`print()` desde Processing): https://trac.qgis.org/issues/19554.pdf
- Lista qgis-developer, *Custom processing script instabilities* (2021): https://lists.osgeo.org/pipermail/qgis-developer/2021-June/063798.html
- QGIS bug #4139 (caché de GDAL ¼ de RAM): https://issues.qgis.org/issues/4139
- QGIS issue #57380 (caché muy alta cierra QGIS): https://www.github.com/qgis/QGIS/issues/57380
- force4qgis, *multiprocessing not working* (abre nuevas instancias de QGIS): https://bitbucket.org/hu-geomatics/force4qgis/issues/22/multiprocessing-not-working-for-me
- PyO3 0.26.0, renombre `allow_threads` → `detach`: https://newreleases.io/project/cargo/pyo3/release/0.26.0
- Migración de complementos a QGIS 4 / Qt6: https://plugins.qgis.org/docs/migrate-qgis4
- Earth Search (Element 84): https://github.com/Element84/earth-search — API viva consultada: https://earth-search.aws.element84.com/v1
- Metadatos de crates: API de crates.io (`/api/v1/crates/<nombre>`), consultada el 2026-12-12; código fuente de `async-tiff` 0.4.0 y `proj-core` 0.13.1 inspeccionado.

### 10 septdecies. GeoIA: segmentación v2 y detección (fase 4)

**Segmentación v2.** `SegModel<N: SegNet>` (`model.rs`) separa la red de su
carga/guardado/inferencia/entrenamiento; `UNet` y `ResUNet` la implementan.
`ResUNet` (`resunet.rs`) es una U-Net con encoder `ResNet<BasicBlock>` 18/34
(`resnet.rs`, nombres de torchvision salvo `downsample.0/1` →
`downsample.conv/bn`, traducidos por expresión regular al cargar y guardar), y
carga el encoder preentrenado de torchvision (BSD-3-Clause) con
`load_weights(ruta, Some("encoder."))`. `train` es genérico, admite
decaimiento coseno y devuelve la red de la mejor época de validación
(`Trained { model, reports, epoch }`); la cota de memoria pasa a
`train_bytes(params, scratch, batch)` con 6 copias de los parámetros (pesos,
gradiente, 2 momentos de Adam, copia de la mejor, margen de BatchNorm). El
ejemplo `train_segmenter` mide el pico de RSS con un hilo que muestrea cada
100 ms (la v1 lo medía solo al final de cada época). CI: `ResUNet` comparada
con la misma red en PyTorch/torchvision (`resunet_matches_pytorch`). Prueba
04 v2: ResNet-18 preentrenada, 25 épocas, lr 5e-4 coseno. **Resultados
pendientes.**

**Detección (fase 4).** `detect.rs` (Rust puro, sin `nn`): anclas
(`AnchorGenerator` de torchvision: tamaños `(x, ⌊x·2^⅓⌋, ⌊x·2^⅔⌋)`,
proporciones 0,5/1/2, redondeo al par), `decode` (`BoxCoder` 1,1,1,1, recorte
`ln(1000/16)`), NMS, bilineal `align_corners=False`, `postprocess`
(umbral → top-k por nivel → recorte → NMS → 300) y GeoJSON en coordenadas del
mapa. `retinanet.rs` (`nn`): ResNet-50 + FPN (P3–P7, P6 desde P5) + cabezas,
con los nombres de torchvision; carga los pesos de DeepForest
(`weecology/deepforest-tree`, MIT) quitando `model.` y el `.0.` de
`Conv2dNormActivation`. Preprocesado de torchvision: `/255`, ImageNet,
redimensionado del lado menor a 800 (máx. 1333), relleno a 32.
`detect_raster` recorre parches de 400 con 5 % de solape (como
`predict_tile`), reserva memoria por parche y une con NMS 0,15. Valores por
defecto de DeepForest (umbral 0,1, NMS 0,05) **sin verificar**: la prueba 05
los lee del paquete real. CI: `retinanet_matches_torchvision` compara
preprocesado, salidas crudas de los 5 niveles y anclas con torchvision (pesos
aleatorios). Prueba 05 (FloRast_pruebas): FloRast frente al DeepForest de
Python con los mismos pesos y fotos NEON, y ambos frente a la verdad (IoU ≥
0,4). **Resultados pendientes.** Cota de memoria `scratch_bytes` sin medir.

**Primera corrida (21b1d3e).** CI: fallaron las pruebas de conteo de
parámetros, no la red: burn cuenta como parámetros la media y la varianza de
BatchNorm (`RunningState` se visita con `visit_float`), PyTorch no. Las cifras
esperadas suman ahora 2 × canales de BatchNorm. Prueba 05: FloRast 391/592
aciertos (precisión 0,57, exhaustividad 0,66) frente a DeepForest 2.1.0 420/592
(0,61 / 0,71); 618 de 681 cajas emparejadas, diferencia media de bordes 0,85 px.
Causa encontrada: las fotos NEON declaran nodata 255 en RGB de 8 bits;
`read_chip` lo volvía NaN (→ 0 en la red) mientras DeepForest usa 255.
`DetectOptions::use_nodata` (por defecto `false`, como DeepForest) y
`read_chip_with`. Configuración de DeepForest confirmada en el paquete real:
umbral 0,1, NMS 0,05, 800/1333, ImageNet, top-k 1000, 300 detecciones.
FloRast: RSS pico 283 MiB; 56 s frente a 16 s de PyTorch (optimizar).

**Fase 5 (Python).** `florast.segment` (un `Job` del motor con
`prepare_segment`), `florast.model_info` (solo la cabecera) y
`florast.detect_trees`: la detección no es un `MapJob`, así que corre en un
hilo propio (`DetectJob`: `progress`/`cancel`/`done`/`wait`/`result`, con el
GIL liberado en las esperas y cancelación al soltarlo). Usa el presupuesto, la
caché y el runtime de E/S del `Engine`, y reserva 2 × los pesos. El wheel
incluye ahora `florast-ml` con `nn` (burn). CI GeoIA: construye el wheel y
corre `test_api.py GeoIA` (errores claros sin modelo; sin red). Entrenar desde
Python: ver el registro del 2026-12-22.

**Fase 6 (documentación).** Guía de uso §4.12–4.13 (ES y EN) y límites
actualizados. El PDF de la guía no se regeneró.

**Segunda corrida (f8f8b15).** CI: RetinaNet frente a torchvision, logits
máx 2,9e-6, regresión 1,9e-6, anclas idénticas; U-Net ResNet-18 frente a
PyTorch 6e-8. Prueba 05 (FloRast_pruebas 6ee9d52): **688 de 688 cajas
idénticas a DeepForest 2.1.0** (borde máx 6e-5 px, puntaje 9e-7); ambos 420
aciertos de 592 (precisión 0,61, exhaustividad 0,71, IoU ≥ 0,4). FloRast 98 s
frente a 25 s de PyTorch en 4 vCPU (pendiente optimizar); RSS pico 283 MiB.

**Registro del 2026-12-22.**

- *CI de la fase 5 (72e3a33, a9e2cd5): falló* el paso del wheel, no las redes. `build_wheel.ps1` cambia de carpeta
  antes de llamar a maturin, y con `-Out wheels` relativo el wheel quedaba en `crates/florast-py/wheels`.
  Ahora la ruta se resuelve desde la carpeta de quien llama (comprobado con programas de reemplazo). Las pruebas
  GeoIA de Python aún **no se han ejecutado nunca**.
- *Entrenar desde Python*: `fit.rs` (`fit_segmenter`) hace el camino completo (abrir, dividir por bloques,
  normalizar con los chips de entrenamiento, entrenar, guardar el mejor, medir en prueba) y
  `florast.train_segmenter` lo expone como `TrainJob`. `DetectJob` y `TrainJob` comparten `Background`.
  `DetectJob.done` pasa a ser propiedad, como en `Job`. Pruebas en `test_api.py` (entrenar → segmentar → ajuste
  fino, cancelación, errores). **No verificado:** solo pasó clippy; falta la CI.
- *Prueba 04 v2* (FloRast 21b1d3e, 25 épocas en 83 min): la ResNet-18 preentrenada **no mejora** a la U-Net simple:
  IoU de copa 0,43 frente a 0,45 de la v1 y 0,42 de ExG. La mejor época en validación fue la primera; después la
  pérdida de entrenamiento baja (0,54 → 0,23) y la validación empeora (IoU 0,64 → 0,27): sobreajuste con 12 fotos.
  La validación es una sola foto, así que elegir época con ella es muy ruidoso.
- *Memoria del entrenamiento*, medida al fin: RSS pico 576 MiB frente a una cota `train_bytes` de 1518 MiB
  (ResNet-18, chips de la prueba 04). La cota es segura, pero 2,6 veces más alta de lo necesario en este caso.

**Deuda de GeoIA:** detección 4 veces más lenta que PyTorch; entrenar detectores; operaciones de GeoIA en
`florast-worker` (modo aislado); etiquetas COCO, YOLO y de puntos; estado de Adam en los puntos de control; caso B
(maleza) con un dataset real y caso C (Sentinel-2).

**Segmentación guiada y etiquetado asistido (2026-12-22).** Experimento en las 5 fotos de la prueba 04, sin entrenar:
la unión de las cajas de DeepForest da IoU de copa 0,62, las elipses inscritas 0,57 y afinar por color 0,53, frente a
0,43 de la red entrenada. En bosque cerrado (BART) la red gana (0,77 frente a 0,53). Límites: las cajas se
recuperaron de las figuras de la prueba 05, y DeepForest se entrenó con datos NEON. De ahí sale
`Outline::Ellipse` / `detect_trees(shape="ellipse")`: etiquetas iniciales editables en QGIS que `train_segmenter` lee
directamente. Lo que falta para cerrar el flujo completo: entrenar o ajustar el detector con datos propios.

**Entrenar el detector (2026-12-22).** `fit_detector.rs` / `florast.train_detector`: ajuste fino de la RetinaNet desde
DeepForest u otro detector de FloRast. La ResNet-50 queda fija (infiere sin autodiff y sus mapas se copian sin
historia); se entrenan la FPN y las cabezas con Adam, un chip por paso. Pérdida y asignación de anclas de torchvision
(focal α 0,25 γ 2, L1, umbrales 0,4/0,5 con rescate de baja calidad), comparadas en `torch_ref.rs`. Con otro número
de clases, la capa que clasifica parte de cero. Se mide mAP, precisión y exhaustividad del modelo de partida
(época 0) y de cada época, y se guarda solo lo que mejora. Metadatos `arch = "retinanet"`, con `min_size`.
CI en verde (2941567): pérdida igual a torchvision (diferencia relativa máxima 2,1e-7) y pruebas de Python
completas. Prueba 06 con datos reales (OAM-TCD, 160/40/60 fotos, 5 épocas, 188 min): mAP de prueba 0,10 → 0,44,
exhaustividad 0,24 → 0,58, precisión 0,16 → 0,21. Muchas cajas de más con el umbral 0,1; la validación aún subía en la
última época. **No verificado:** la memoria real y la precisión con umbrales más altos.

**Memoria al cancelar (2026-12-22).** La prueba completa de la wheel 0.0.6 falló una vez en la CI: al cancelar quedaban
7 MB reservados. Las teselas que ya estaban en el pool de cómputo seguían descomprimiéndose y devolvían su reserva unos
instantes después de que el trabajo se daba por terminado. Ahora `ComputePool` cuenta esas tareas abandonadas, no ejecuta
las que seguían en cola, y `run_job` espera a las demás dentro de `DRAIN_DEADLINE`. Un bloque cancelado durante la lectura
suelta su reserva antes de avisar.

**Panel de etiquetado (2026-12-25).** `label_segmentation` / `label_detection` (y `python -m florast label-…`): dibujar
las etiquetas sin salir de FloRast. Decisiones:

- *Navegador y no una ventana propia*: solo usa la biblioteca estándar de Python (`http.server`) y una página sin
  dependencias. Tkinter no viene en todos los Python y no mueve bien una imagen grande.
- *Lectura*: `florast_io::Preview` entrega teselas RGBA de 256 px desde la overview más chica que alcance
  (`CogSource::overviews`); sin overviews lee la resolución completa por partes y promedia. Todo dentro del
  presupuesto del motor. Es solo para mostrar: no toca lo que leen los trabajos.
- *Seguridad*: escucha en `127.0.0.1`, con una clave por sesión en la dirección y comprobación de `Host`; la página
  no puede pedir nada a otro sitio (CSP).
- *No perder trabajo*: guarda solo, con archivo temporal y reemplazo; el original de un archivo ajeno queda en `.bak`;
  se conservan sus demás atributos y los elementos sin geometría; solo guarda la última pestaña abierta.

Deuda: marcar en el panel la zona ya etiquetada para que el entrenamiento ignore el resto (hoy hay que recortar la
imagen), overviews al escribir COG y textos del panel en inglés.

## 10 octodecies. Modelos clásicos — Fase 0: investigación y diseño (2026-12-26)

Objetivo (ver `prompt_florast_modelos_clasicos.md`): entrenar Random Forest y SVM con el mismo flujo que la U-Net y
aplicarlos con `segment`. En esta fase se leyó código y se inspeccionaron datos; **no se compiló, entrenó ni midió
ningún modelo**. Los tiempos y tamaños de más abajo son estimaciones.

### Crates: qué se vio en su código

| Crate | Por qué no alcanza |
|---|---|
| `linfa-ensemble` / `linfa-trees` 0.9.0 | Sortea las variables **por árbol**, no por nodo: no es el Random Forest habitual. La hoja guarda solo la clase, sin probabilidades. Usa `ndarray` 0.16 (FloRast, 0.17) |
| `linfa-svm` 0.9.0 | Con kernel denso arma la matriz completa n × n. Hasta 10 millones de iteraciones o más, sin forma de cancelar |
| `smartcore` 0.9.1, bosque | El más completo: semilla, pesos, probabilidades, importancia. Pero los nodos son privados (solo se sacan serializando con serde) y no se puede cancelar |
| `smartcore` 0.9.1, SVM | La caché del kernel es un `HashMap` sin límite de tamaño. Multiclase por votos, sin probabilidades |
| `biosphere` 0.4.2 | Solo regresión; crea su propio pool de rayon |
| `perpetual` 2.7.1 | Solo boosting; crea su propio pool de rayon |

Ninguno ofrece cancelación ni un límite de memoria.

**Propuesta: implementación propia** en `florast-ml`, con scikit-learn 1.10.0 (BSD-3-Clause) como referencia solo en la
CI. Única dependencia directa nueva: `safetensors` 0.8.0 (Apache-2.0, MSRV 1.80), que ya está en `Cargo.lock` por burn.
Alternativa: `smartcore` para entrenar el bosque, árbol por árbol, y convertir su salida serializada. Ahorra
código, pero ata el formato a detalles internos ajenos y no resuelve el SVM.

### Decisiones de diseño

1. **Sin burn.** Feature nueva `classic` (`florast-io`, `tokio`, `safetensors`), y `nn` = `classic` + burn. `FitImage`,
   `open` y `check` salen de `fit.rs` a un módulo común. Así los modelos clásicos se compilan y prueban rápido.
2. **Lo no etiquetado.** `unlabeled="ignore"` por defecto: sin clase `"fondo"`, mínimo dos clases, y lo no cubierto no
   cuenta ni al entrenar ni al medir. Con `"background"` se comporta como la U-Net.
3. **Ventanas propias, no `ChipGrid`.** `ChipGrid` solapa los chips (paso = mitad por defecto) y pega el último al
   borde, así que repetiría píxeles en la muestra y en las métricas; además rechaza rásteres menores que un chip.
   Se recorren los bloques de `SpatialSplit` recortados al ráster: cada píxel, una vez. No hace falta `chip`.
4. **Fuga entre divisiones.** Con texturas de radio `r`, dos píxeles comparten vecinos hasta una distancia `2r`. Se
   descartan de entrenamiento los píxeles a `2r` o menos de un bloque de otra división; prueba queda completa.
   No detecta imágenes distintas que se pisan entre sí: eso se advierte en la guía.
5. **Muestreo.** Cada píxel recibe una prioridad calculada con (semilla, imagen, fila, columna) y se conservan las
   `samples_per_class` mejores de cada clase. El resultado no depende del orden ni de los hilos, y la memoria es
   fija. La prioridad se pondera por 1 / píxeles del polígono, para que un polígono enorme no ocupe toda la muestra.
6. **Variables** (`features.rs`), sobre valores originales y con la misma función al entrenar y al aplicar: bandas,
   índices `(a − b)/(a + b)` (0 si la suma es 0), ExG, y media y desviación en ventana. La lista va en el modelo.
7. **Sin dato: se cambia la propuesta del prompt.** Si bastara con que faltara *una* banda, se perderían píxeles
   válidos: las fotos NEON declaran nodata = 255, que también es el blanco. Medido en las 18 fotos de la prueba 04:
   en TEAK_718, 11,19 % de los píxeles tiene alguna banda en 255 y solo 0,04 % las tres; en TEAK_049, 3,46 % y
   0,11 %. **Regla: falta el píxel solo si faltan todas las bandas**, como en la U-Net; si no, se usa el valor tal
   cual. Un valor no finito (NaN) sí anula el píxel. Las texturas saltan a los vecinos sin dato.
8. **Inferencia.** Fuente de bloques propia (`PixelClassification`): lee la ventana más `r` y predice cada píxel una
   vez. `tile` y `overlap` no aplican: si se indican con un modelo clásico, `segment` da error.
9. **Formato.** `ModelInfo` suma un campo opcional `classic` (tipo, variables, parámetros, normalización del SVM).
   `version` sigue en 1: los modelos actuales se leen igual, y FloRast 0.0.6 rechaza los nuevos con «arquitectura
   no soportada». Los hijos de un nodo deben tener índice mayor que su padre: eso descarta ciclos al cargar.

### Random Forest

- División exacta con Gini, sorteo de √p variables **por nodo**, bootstrap por pesos y votación por promedio de las
  probabilidades de las hojas, como scikit-learn.
- Semilla de cada árbol = mezcla de (semilla, número de árbol): igual resultado con cualquier número de hilos. Los
  árboles corren en el `ComputePool` del motor, tantos a la vez como quepan en el presupuesto; la cancelación se
  revisa en cada nodo y se espera a las tareas en curso antes de devolver.
- Umbrales en `f32` redondeados hacia abajo: para entradas `f32`, `x ≤ umbral` da lo mismo que con el umbral `f64` de
  scikit-learn. Los modelos exportados deberían coincidir en cada hoja.
- No usa validación: `val_fraction` = 0 por defecto en este modelo. En prueba se miden todos los píxeles etiquetados.

### SVM

- Uno contra el resto, con SMO. La matriz de kernel es la misma para todas las clases, así que se comparte su caché
  (por filas, tamaño fijo reservado en el presupuesto, descarte de la menos usada).
- Variables normalizadas con la muestra de entrenamiento. `gamma` por defecto = 1 / número de variables.
- RBF limitado a 2 000 muestras por clase por defecto; más, solo si se pide.
- **Probabilidades:** softmax con una sola escala, ajustada con los bloques de validación. Con Platt por clase, la
  más probable puede no ser la que elige `segment`; con una escala común siempre coinciden. Sin validación, el
  modelo sirve para clases y `probabilities=True` da un error claro.

### Costo estimado (no verificado; se mide en la CI)

| | Cuenta | Orden de magnitud |
|---|---|---|
| Bosque, aplicar a 100 Mpx | 100 árboles × ~20 niveles = 2 000 pasos por píxel, a 2–5 ns | 7–17 min con 1 hilo |
| SVM RBF, aplicar a 100 Mpx | 2 000 vectores × 10 variables + 2 000 exponenciales por píxel | 10–40 min con 1 hilo |
| SVM RBF, matriz de 24 000 muestras | n² × 4 bytes | 2,1 GiB: por eso la caché tiene tamaño fijo |
| Bosque, archivo | 100 árboles × hasta ~10 000 nodos | decenas de MB como máximo |

Contra lo que suponía el prompt, el bosque tampoco es barato en un ortomosaico. Si la medida lo confirma, se
evaluará limitar la profundidad o el número de árboles por defecto. Nyström queda para la Fase 3, solo si hace falta.

### API

`train_classifier` como en el prompt, con estos cambios: sin `chip`; `block=512`; `val_fraction` según el modelo; `samples_per_class`
5 000 (2 000 con RBF). Los parámetros de otro modelo dan error. `TrainJob.result()` trae
`classes`, `samples` por clase y división, `test`, `val`, `importance` (bosque) y `warnings`, por ejemplo «la clase X no
quedó en prueba». Una clase sin muestras de entrenamiento es un error.

### Datos para la evidencia

- **Prueba 07, área quemada de Penco** (principal; 6 bandas de Sentinel-2, `unlabeled="background"`). Referencias ya
  medidas: IoU 0,66 la U-Net y 0,65 dNBR. La mejora posible es poca: los dos mapas ya coinciden mucho entre sí.
- **Prueba 04, copas NEON** (caso difícil, RGB). Referencias: 0,45 la U-Net y 0,42 ExG. La forma de las copas importa,
  así que es razonable esperar que un modelo por píxel no gane.
- **Nuevo: Kulen, Camboya** (Zenodo 18547836, CC-BY-4.0, 57 KB). Las dos anteriores tienen solo dos clases; ésta cubre
  el uso típico: 437 polígonos, 12 clases, revisados en terreno en marzo-abril de 2021. Hay Sentinel-2 del
  09-03-2021 con 0,5 % y 1,2 % de nubes en las dos teselas principales. Límites vistos al abrirlo: «Rubber plantation» tiene 2
  polígonos y no alcanza para tres divisiones; los de «Cashew plantation» son chicos (mediana 0,2 ha, unos 20 píxeles
  de 10 m); el borde sur queda fuera de esas dos teselas. Falta comprobar que los polígonos calcen con la imagen.

### CI propuesta

Un trabajo aparte en `geoia.yml`, en paralelo con el actual (que tarda de 5 a 8 min): `windows-latest`, `--features classic`
sin burn, con scikit-learn para generar las referencias en `tools/ml-ref`. Las pruebas de Python siguen en el trabajo
actual. La prueba con datos reales va en `FloRast_pruebas`, con su propio workflow que no toca los de las pruebas 04 y 07.

### Decisiones del usuario (2026-12-26): aprobadas las tres

1. Implementación propia, con `safetensors` como única dependencia directa nueva.
2. Trabajo nuevo en `geoia.yml`, con scikit-learn solo en la CI.
3. Kulen como prueba multiclase, además de las pruebas 04 y 07.

### Fase 1: base común (2026-12-26)

- `images.rs` (feature `classic`): `FitImage`, `open` y las revisiones de entrada, movidas desde `fit.rs` sin cambiar su
  lógica. `nn` ahora incluye `classic`. `safetensors` entra en la Fase 2, cuando haya un modelo que guardar.
- `features.rs`: `FeatureSet` (bandas, índices, ExG, media y desviación en ventana). Las texturas suman los vecinos
  siempre en el mismo orden, sin sumas acumuladas: su redondeo dependería de dónde empieza el bloque.
- `sampling.rs`: `PixelData` (ventanas sin solape, clase de cada píxel, lectura de variables) y `sample_pixels`.
- `Labels` suma `ids`, `class_of` y `pixel_counts`.

**Cambios respecto del diseño aprobado:**

- *Sin dato según el tipo.* «Faltan todas las bandas» se justifica en enteros sin signo, donde el nodata puede ser un
  color. En rásteres con signo o decimales suele ser un valor imposible (−9999): tomarlo como dato arruinaría las
  texturas y la normalización del SVM. Ahí basta con que falte **una** banda.
- *La distancia `2r` también separa validación de prueba*, no solo entrenamiento del resto.
- `block` debe ser mayor que `2r`; si no, error.

**Pruebas (en el PC, sintéticas, 0,13 s):** 41 en verde, 10 de ellas nuevas. Verifican: variables contra su definición, también en
los bordes; resultado idéntico bit a bit con cuatro particiones en bloques; ningún píxel repetido; misma semilla,
misma muestra, sin importar el orden; reparto entre polígonos (uno de 10 000 píxeles no ahoga a diez de 100); ningún
vecino compartido entre divisiones; memoria devuelta al terminar, al cancelar y cuando no cabe.

**No verificado:** lectura de archivos reales y memoria real. Las pruebas usan rásteres en memoria; con COG se
probará en la Fase 2, de punta a punta.

### Fase 2: Random Forest (2026-12-26)

- `forest.rs`: entrenamiento y predicción, sin dependencias. `classify.rs`: `PixelClassification`, la fuente de bloques
  que aplica cualquier `PixelModel`. `fit_classifier.rs` (feature `classic`): de rásteres y GeoJSON a un modelo medido.
- `ModelInfo.classic` lleva las variables y los parámetros. `prepare_segment` ahora compila sin `nn`: aplica modelos
  clásicos y, si le dan una red, dice que esa compilación no la trae.
- Python: `train_classifier`; `segment` y `model_info` aceptan el modelo que deja.

**Cambios respecto del diseño aprobado:**

- `block` por defecto no es 512, sino un décimo de la imagen más chica, entre 16 y 512 (y siempre mayor que `2r`):
  con 512, una imagen de 1 000 px tendría 4 bloques y casi nunca alcanzaría para dividir.
- `samples` trae los píxeles usados y disponibles de entrenamiento de cada clase; los de validación y prueba son el
  `pixels` de sus métricas.
- El exceso de verde se pide con `indices=["exg"]` y usa las bandas 1, 2 y 3 como rojo, verde y azul.

**Pruebas en el PC (sintéticas; compilación sin optimizar):**

- 47 unitarias y 4 de punta a punta (COG y GeoJSON → modelo → COG): mismo archivo con 1 y con 4 hilos, memoria
  devuelta, sin dato, probabilidades que suman 1 y coinciden con la clase, archivos cortados o alterados.
- Contra scikit-learn 1.9.1 (la CI fija 1.10.0): un bosque de scikit-learn aplicado en FloRast no cambió ninguna
  clase en 4 000 píxeles. Entrenando con los mismos datos, exactitud media de 5 semillas: 0,8977 FloRast y 0,8984
  scikit-learn.

**En la CI** (Windows, compilación optimizada, scikit-learn 1.10.0): mismos resultados contra scikit-learn. Aplicar 100
árboles (111 716 nodos) tomó 10,8 y 14,6 µs por píxel en un hilo, en dos corridas: 18–24 min para 100 Mpx con un hilo,
sin contar lectura ni texturas. Es más que los 7–17 min estimados.

**No verificado:** el tiempo real en un ortomosaico con varios hilos, y datos reales (Fase 4).

### Fase 3: SVM (2026-12-26)

- `svm.rs`: SMO con par de segundo orden (el de libsvm), una clase contra el resto, kernel lineal y RBF. Las clases
  comparten una caché de filas del kernel de tamaño fijo (hasta 256 MiB; menos si el presupuesto no alcanza). Con dos
  clases se resuelve un solo problema. La lineal se guarda como un peso por variable, sin vectores.
- Probabilidades: softmax con una sola escala, ajustada con hasta 1 000 píxeles de validación por clase, ponderados
  por los que había. Sin validación el modelo da clases, y pedir probabilidades es un error que dice cómo resolverlo.
- `ClassifierOptions.model` elige entre `ClassicModel::Forest` y `ClassicModel::Svm`. En Python: `model="svm"`, `kernel`,
  `c`, `gamma`. Las opciones del otro modelo dan error.
- Tope de pasos por clase (200 por píxel de la muestra, mínimo un millón) con aviso si no convergió. libsvm no lo
  tiene por defecto: con tolerancia 1e-5 y kernel lineal, el generador de la referencia no terminó en 15 minutos.

**Pruebas en el PC (sintéticas, sin optimizar, scikit-learn 1.9.1):** 52 unitarias y 5 de punta a punta. Contra
`OneVsRestClassifier(SVC)`, tolerancia 1e-4, 1 500 píxeles de muestra y 4 000 de prueba:

| Kernel | Diferencia máxima de la función de decisión | Píxeles con otra clase |
|---|---|---|
| RBF | 1,9e-4 | 0 de 4 000 |
| Lineal | 1,6e-3 | 2 de 4 000 |

**No verificado:** las pruebas de Python de la SVM y su tiempo por píxel optimizado (los mide la CI), la memoria real y
los datos reales (Fase 4). Nyström sigue pendiente de esa medida.

### Fase 4: datos reales (2026-12-27)

Prueba 10 de FloRast_pruebas (FloRast `656a7e6`, opciones por defecto, límite de 1024 MiB): ningún modelo gana siempre.

| Caso | Random Forest | SVM RBF | SVM lineal | U-Net | Método simple |
|---|---|---|---|---|---|
| Penco, IoU de quemado | 0,61 | 0,59 | 0,52 | 0,66 | 0,65 (dNBR) |
| Copas NEON, IoU de copa | 0,35 | 0,40 | 0,50 | 0,45 | 0,42 (ExG) |
| Kulen, 11 clases, exactitud | 0,64 | 0,57 | 0,56 | — | 0,51 (promedio más cercano) |

- Las métricas de FloRast coinciden con las calculadas aparte con rasterio y NumPy. Memoria real máxima: 402 MiB.
- Aplicar en Kulen (18,4 Mpx): 193 s Random Forest, 4,5 s SVM lineal y 2 857 s SVM RBF, con 15 983 vectores. Nyström
  queda justificado por esa medida, pero no está hecho.

### Fase 5: documentación (2026-12-27)

Guía de uso §4.17 (ES y EN): cuándo conviene cada modelo, solo con lo medido en la prueba 10.

### Semilla de las redes (2026-12-27)

`test_train_then_segment` falló una vez en la CI (IoU 0) en un commit que no tocaba código. `seed` fijaba la división, el
orden y los aumentos, pero no los pesos iniciales: burn los sortea con un generador único del proceso, y recién al usarlos.
Ahora `SegModel::seeded` y `RetinaNetModel::load_for_training` siembran y sortean todo bajo un mismo candado, y los
constructores sin semilla también lo toman: sin eso, crear otra red a la vez cambiaba el sorteo (visto en la CI). Con los
datos de esa prueba, 12 semillas dieron un IoU de 0,99 o más; una pasó 12 épocas marcando solo fondo antes de aprender.
La falla original no se pudo repetir, porque sus pesos no se conocen: que fuera un mal sorteo es lo más probable, no algo
comprobado.
