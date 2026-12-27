# FloRast developer guide

[Español](../GUIA_DE_DESARROLLO.md) | **English**

How to build FloRast, run its tests and find your way in the code. The rules for proposing changes are in
[CONTRIBUTING.en.md](../../CONTRIBUTING.en.md).

## 1. What you need

- Windows 64-bit. FloRast is not built or tested on other systems yet.
- [Rust](https://rustup.rs) 1.95 or later, with the Visual Studio C++ build tools that `rustup` asks for.
- Python 3.10 or later and `python -m pip install "maturin>=1.16,<2"`, only for the Python package.

GDAL and PyTorch are not needed, neither to build nor to test.

## 2. Get the code and build it

```powershell
git clone https://github.com/Felipe-Flores-creator/FloRast.git
cd FloRast
cargo build --workspace
```

To build and install the Python package:

```powershell
.\crates\florast-py\build_wheel.ps1 -Maturin maturin -Python python -Out wheels
python -m pip install (Get-ChildItem wheels\*.whl).FullName
```

`florast-py` includes the neural networks, which take the longest to compile. With little memory, limit the parallel jobs
(`$env:CARGO_BUILD_JOBS = 1`) or build only the crate you are changing (`cargo build -p florast-ops`).

## 3. Run the tests

| What | Command |
|---|---|
| One crate (the usual while working) | `cargo test -p florast-ops` |
| Classic models | `cargo test --release -p florast-ml --features classic` |
| Neural networks | `cargo test --release -p florast-ml --features nn` |
| Everything in Rust | `cargo test --workspace` |
| Python package, installed in the folder `pyt` | `python -I -X utf8 crates\florast-py\tests\test_api.py pyt` |
| Lints | `cargo clippy -p florast-ops --all-targets -- -D warnings` |

To install the package in that folder: `python -m pip install --target pyt (Get-ChildItem wheels\*.whl).FullName`.

The comparisons with PyTorch and scikit-learn need reference files made by the scripts in `tools/ml-ref/`;
`.github/workflows/geoia.yml` shows how to create them. The scripts that compare with GDAL and other tools are in
`tests/reference/`, and the measured results in [STABILITY.md](../STABILITY.md) (Spanish).

GitHub Actions runs `tests.yml` and `geoia.yml` on every pull request that touches the code.

## 4. Where things are

| Folder | What it does |
|---|---|
| `crates/florast-core` | Raster types, block grid, memory budget, jobs, progress and cancellation |
| `crates/florast-io` | Reads GeoTIFF/COG (local or HTTP) and writes COG |
| `crates/florast-ops` | Indices, masks, reclassification, focal filters, temporal reductions |
| `crates/florast-warp` | Reprojection, resampling and mosaics |
| `crates/florast-stac` | STAC search and temporal composites |
| `crates/florast-vector` | GeoJSON polygons, rasterization, clipping, zonal statistics |
| `crates/florast-lidar` | LAS/LAZ point clouds to raster |
| `crates/florast-sr` | Sentinel-2 super-resolution |
| `crates/florast-ml` | Labels, sampling, classic models, neural networks, segmentation and detection |
| `crates/florast-py` | Python package (PyO3) |
| `crates/florast-worker` | Separate process for the isolated mode |
| `qgis/` | QGIS plugin (GPL-2.0-or-later) |
| `vendor/async-tiff` | Patched copy of a dependency; see `vendor/README.md` |

The design, and why each decision was made, is in [DESIGN.md](../DESIGN.md) (Spanish). `cargo doc --no-deps --open` builds
the documentation written in the code.

## 5. Rules of the code

- **Memory is reserved before it is used.** Data is processed by blocks and never loaded whole.
- **Jobs can be cancelled.** Long loops check the `CancelToken`.
- **No `unsafe`, `unwrap`, `expect` or `panic` in the library.** The compiler and clippy reject them. Errors are returned
  as `FloRastError`, with a message that tells the user what to do.
- **Output files appear only when complete**: they are written to a temporary file and renamed at the end.
- **New behaviour comes with a test.** If there is a trusted tool that does the same, compare with it.
- New dependencies are discussed in an issue first. Those that need a C compiler or have a GPL, LGPL or AGPL license are
  not accepted in the library.

## 6. Example: adding a spectral index

1. Add the formula to `crates/florast-ops/src/index.rs`, next to `ndvi`.
2. Add a test in `crates/florast-ops/tests/ops.rs` with values worked out by hand.
3. Run `cargo test -p florast-ops`.
4. To offer it in Python, add it to the index list in `crates/florast-stac/src/composite.rs` (look for `Nbr`) and to both user guides.
