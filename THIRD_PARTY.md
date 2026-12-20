# Componentes de terceros / Third-party components

FloRast es MIT (ver `LICENSE`). Incluye además / FloRast is MIT (see `LICENSE`). It also includes:

| Componente / Component | Origen / Source | Licencia / License |
|---|---|---|
| Pesos de la red SEN2SRLite de 2,5 m (`models/sen2srlite_rgbn_x4`), convertidos con `tools/sr-weights/convert.py`. Las redes `florast_*` parten de SEN2SRLite y se reentrenaron con `tools/sr-weights/train.py` (MIT) / 2.5 m SEN2SRLite weights, converted; the `florast_*` networks start from SEN2SRLite and were retrained | [tacofoundation/SEN2SR](https://huggingface.co/tacofoundation/SEN2SR), ESA OpenSR | CC0-1.0 |
| `vendor/async-tiff` (modificado / modified) | [developmentseed/async-tiff](https://github.com/developmentseed/async-tiff) | MIT |
| Dependencias de Rust / Rust dependencies | `Cargo.lock` | La de cada una / Each one's own |

La red sigue la arquitectura SPAN (*Swift Parameter-free Attention Network*), reimplementada en Rust
para FloRast sin copiar código. / The network follows the SPAN architecture, reimplemented in Rust for
FloRast without copying code.

El complemento de QGIS (`qgis/`) es GPL-2.0-or-later. / The QGIS plugin (`qgis/`) is GPL-2.0-or-later.
