# Guía de desarrollo de FloRast

**Español** | [English](en/DEVELOPER_GUIDE.md)

Cómo compilar FloRast, correr sus pruebas y ubicarse en el código. Las reglas para proponer cambios están en
[CONTRIBUTING.md](../CONTRIBUTING.md).

## 1. Qué se necesita

- Windows de 64 bits. FloRast todavía no se compila ni se prueba en otros sistemas.
- [Rust](https://rustup.rs) 1.95 o posterior, con las herramientas de C++ de Visual Studio que pide `rustup`.
- Python 3.10 o posterior y `python -m pip install "maturin>=1.16,<2"`, solo para el paquete de Python.

No hacen falta GDAL ni PyTorch, ni para compilar ni para probar.

## 2. Bajar el código y compilarlo

```powershell
git clone https://github.com/Felipe-Flores-creator/FloRast.git
cd FloRast
cargo build --workspace
```

Para construir e instalar el paquete de Python:

```powershell
.\crates\florast-py\build_wheel.ps1 -Maturin maturin -Python python -Out wheels
python -m pip install (Get-ChildItem wheels\*.whl).FullName
```

`florast-py` incluye las redes neuronales, que son lo que más tarda en compilar. Con poca memoria, limite los trabajos en
paralelo (`$env:CARGO_BUILD_JOBS = 1`) o compile solo el módulo que está cambiando (`cargo build -p florast-ops`).

## 3. Correr las pruebas

| Qué | Comando |
|---|---|
| Un módulo (lo habitual al trabajar) | `cargo test -p florast-ops` |
| Modelos clásicos | `cargo test --release -p florast-ml --features classic` |
| Redes neuronales | `cargo test --release -p florast-ml --features nn` |
| Todo lo de Rust | `cargo test --workspace` |
| Paquete de Python, instalado en la carpeta `pyt` | `python -I -X utf8 crates\florast-py\tests\test_api.py pyt` |
| Avisos del código | `cargo clippy -p florast-ops --all-targets -- -D warnings` |

Para instalar el paquete en esa carpeta: `python -m pip install --target pyt (Get-ChildItem wheels\*.whl).FullName`.

Las comparaciones con PyTorch y scikit-learn necesitan archivos de referencia que crean los scripts de `tools/ml-ref/`;
`.github/workflows/geoia.yml` muestra cómo. Los scripts que comparan con GDAL y otras herramientas están en
`tests/reference/`, y los resultados medidos en [STABILITY.md](STABILITY.md).

GitHub Actions corre `tests.yml` y `geoia.yml` en cada *pull request* que toque el código.

## 4. Dónde está cada cosa

| Carpeta | Qué hace |
|---|---|
| `crates/florast-core` | Tipos ráster, grilla de bloques, presupuesto de memoria, trabajos, avance y cancelación |
| `crates/florast-io` | Lee GeoTIFF/COG (local o HTTP) y escribe COG |
| `crates/florast-ops` | Índices, máscaras, reclasificación, filtros focales, reducciones temporales |
| `crates/florast-warp` | Reproyección, remuestreo y mosaicos |
| `crates/florast-stac` | Búsqueda STAC y composiciones temporales |
| `crates/florast-vector` | Polígonos GeoJSON, rasterizado, recorte, estadísticas zonales |
| `crates/florast-lidar` | Nubes de puntos LAS/LAZ a ráster |
| `crates/florast-sr` | Superresolución de Sentinel-2 |
| `crates/florast-ml` | Etiquetas, muestreo, modelos clásicos, redes neuronales, segmentación y detección |
| `crates/florast-py` | Paquete de Python (PyO3) |
| `crates/florast-worker` | Proceso separado del modo aislado |
| `qgis/` | Complemento de QGIS (GPL-2.0-or-later) |
| `vendor/async-tiff` | Copia corregida de una dependencia; ver `vendor/README.md` |

El diseño y el porqué de cada decisión están en [DESIGN.md](DESIGN.md). `cargo doc --no-deps --open` arma la
documentación escrita en el código.

## 5. Reglas del código

- **La memoria se reserva antes de usarla.** Los datos se procesan por bloques y nunca se cargan enteros.
- **Los trabajos se pueden cancelar.** Los ciclos largos consultan el `CancelToken`.
- **Sin `unsafe`, `unwrap`, `expect` ni `panic` en la librería.** El compilador y clippy los rechazan. Los errores se
  devuelven como `FloRastError`, con un mensaje que diga al usuario qué hacer.
- **Los archivos de salida aparecen solo cuando están completos**: se escriben en un temporal y se renombran al final.
- **Lo nuevo viene con una prueba.** Si hay una herramienta confiable que haga lo mismo, se compara con ella.
- Las dependencias nuevas se conversan antes en un *issue*. En la librería no se aceptan las que necesitan un compilador de
  C ni las que tienen licencia GPL, LGPL o AGPL.

## 6. Ejemplo: agregar un índice espectral

1. Agregue la fórmula en `crates/florast-ops/src/index.rs`, junto a `ndvi`.
2. Agregue una prueba en `crates/florast-ops/tests/ops.rs` con valores calculados a mano.
3. Corra `cargo test -p florast-ops`.
4. Para ofrecerlo en Python, súmelo a la lista de índices de `crates/florast-stac/src/composite.rs` (busque `Nbr`) y a las dos guías de uso.
