# FloRast — Provenance review

Review of where the code, data and documentation in this repository come from and under which license, in the spirit of
the OSGeo incubation provenance review. Reviewed on 2026-12-26, version 0.0.6 plus unreleased changes.

## Summary

| Part | License | Copyright holder |
|---|---|---|
| Library, tools, tests and documentation | MIT | Felipe Flores Cuadra |
| QGIS plugin (`qgis/`) | GPL-2.0-or-later | Felipe Flores Cuadra |
| `vendor/async-tiff` (patched copy) | MIT | PistonDevelopers; Development Seed |
| 2.5 m super-resolution weights | CC0-1.0 | ESA OpenSR (SEN2SRLite) |

All of them are licenses approved by the Open Source Initiative, except CC0-1.0, which covers data (model weights), not
code.

## Source code

- Every first-party source file (`.rs`, `.py`, `.ps1`, `.html`) carries an SPDX license identifier and a copyright line.
- All commits up to this review have a single author, Felipe Flores Cuadra. There are no external contributions yet, so
  no contributor agreements are pending. From now on, contributors accept the license terms in
  [CONTRIBUTING.en.md](../../CONTRIBUTING.en.md) when they open a pull request.
- `vendor/async-tiff` keeps its original license. The changes made to it are in `vendor/async-tiff.florast.patch`.
- Network architectures written again in Rust from published work: SPAN, U-Net, ResNet and RetinaNet. No source code was
  copied; torchvision (BSD-3-Clause) and scikit-learn (BSD-3-Clause) are only used to check results, not distributed.

## License history

Versions 0.0.1 to 0.0.3 used a custom license that was **not** open source. The copyright holder relicensed the project
under MIT on 2026-12-19, starting with version 0.0.4. Commits from before that date are still in the Git history.

## Dependencies

`cargo metadata` lists 638 third-party Rust packages for Windows, including test tools and optional features that are not
shipped. Their declared licenses are MIT, Apache-2.0, BSD-2/3-Clause, ISC, Zlib, 0BSD, Unlicense, BSL-1.0, CC0-1.0,
Unicode-3.0, CDLA-Permissive-2.0 and, in three packages, MPL-2.0 (`buildid`, `colored`, `option-ext`). None is GPL, LGPL or AGPL.
`cfg_block` does not declare its license in its metadata; its license file is Apache-2.0.

To repeat the check: `cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc`.

## Data and images

| File | Origin | License |
|---|---|---|
| `crates/florast-sr/models/sen2srlite_rgbn_x4.safetensors` | SEN2SRLite, ESA OpenSR, converted | CC0-1.0 |
| `crates/florast-sr/models/florast_*.safetensors` | Retrained by the project from SEN2SRLite with Sentinel-2 scenes | MIT |
| `crates/florast-io/tests/data/*.tif` | Test images made with GDAL | MIT |
| `docs/img/ndvi_ohiggins_oeste.png` | Made with FloRast; contains modified Copernicus Sentinel data | MIT |
| `docs/img/dron_parcelas.png` | Derived from an OpenAerialMap image by GJS Consultoria e Projetos | CC-BY-4.0 |

The DeepForest weights (MIT) used by `detect_trees` are not distributed: the user downloads them.

## Dependence on services

FloRast works on local files with no account or key. Sentinel-2 composites read by default from a public STAC catalog
(Earth Search), which can be changed with the `catalog` parameter.
