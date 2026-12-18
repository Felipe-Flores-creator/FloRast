# FloRast

[Español](README.md) | **English**

A Rust raster engine for large-scale satellite imagery that plugs into QGIS **without freezing or
crashing the application**.

FloRast searches a STAC catalog for Sentinel-2 scenes, reads them piece by piece from the cloud
(COG), reprojects them to a common grid (even across UTM zones), computes a spectral index with a
cloud mask and summarises it over time (median, mean, percentiles…). Everything runs block by
block, within a fixed memory limit and with millisecond cancellation.

> **How is it different from GDAL? When should you use one or the other?** See
> [docs/en/FLORAST_AND_GDAL.md](docs/en/FLORAST_AND_GDAL.md).

Status: **0.0.3, under development**. Tested on Windows 11 with QGIS 4.4. Python package on PyPI:
`pip install florast` (64-bit Windows).

## Using it from Python

```python
import florast

job = florast.composite(
    bbox=(-72.04, -34.52, -71.96, -34.46),               # west, south, east, north (degrees)
    datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
    output="ndvi_median.tif",
    index="ndvi",                                        # ndvi, ndwi, nbr, evi
    statistic="median",                                  # median, mean, min, max, count, p90…
    engine=florast.Engine(memory_mib=512),               # optional: memory limit
)
while not job.wait(0.5):          # returns immediately; the work runs in the background
    print(job.progress())
print(job.result())               # job.cancel() stops it at any time
```

To run the engine in a separate process (if it fails, the calling process stays alive):
`florast.isolated.composite(...)`, with the same parameters.

### Polygons, without GDAL

```python
# Composite clipped to a polygon (no data outside it).
job = florast.composite(aoi="farm.geojson", datetime="2026-01-01T00:00:00Z/2026-01-31T23:59:59Z",
                        output="ndvi_farm.tif")

# Per-polygon statistics: count, sum, mean, min, max and standard deviation.
job = florast.zonal_stats("ndvi_median.tif", "paddocks.geojson", "ndvi_by_paddock.csv", band=1)
job.result()
rows = florast.read_zonal_csv("ndvi_by_paddock.csv")
```

The raster can be local or an `http(s)://` URL (tiled or striped GeoTIFF, uncompressed or
with Deflate, LZW, ZSTD or JPEG, such as drone orthomosaics). Polygons are given as GeoJSON (lon/lat or with an EPSG
code). Same result as `gdal_rasterize` + NumPy and as QGIS zonal statistics (see
`docs/STABILITY.md`).

### Mosaics and LiDAR

```python
# Merges images or elevation models, even with different CRS, resolution or nodata.
job = florast.mosaic(["a.tif", "b.tif", "c.tif"], "mosaic.tif")

# LAS/LAZ to a surface model (maximum) and a terrain model (ground points).
job = florast.lidar_to_raster(["cloud.laz"], "dsm.tif", resolution=1.0)
job = florast.lidar_to_raster(["cloud.laz"], "dtm.tif", resolution=1.0,
                              statistic="mean", classes=[2])
```

Memory does not depend on the number of files or points: each block reads only what touches it.
Checked against `gdalwarp` and PDAL (see `docs/STABILITY.md`, Spanish only).

### Choosing memory and speed

```python
engine = florast.Engine(profile="ahorro")       # "saver": 256 MB and 2 cores, leaves the computer free, slower
engine = florast.Engine(profile="equilibrado")  # "balanced", the default: half of the available RAM
engine = florast.Engine(profile="rapido")       # "fast": more memory for the cache, fewer repeated downloads

# Or with exact numbers (they override the profile):
engine = florast.Engine(memory_mib=1024, threads=4, cache_fraction=0.5)

job = florast.composite(bbox=..., datetime=..., output="ndvi.tif", engine=engine)
print(engine.memory_peak, engine.cache_stats)   # memory peak and tile reads
```

The profile names are Spanish words and are passed exactly as written above.

More memory means fewer downloads and a faster finish (measured: 512 MiB → 1 GiB, from 117 s to
64 s and 4 times less data; see `docs/BENCHMARKS.md`).

## Using it from QGIS

The `qgis/florast_qgis` plugin adds to the Processing Toolbox:

- **FloRast → Spectral index temporal composite (Sentinel-2)**: region given as a rectangle or a
  polygon layer.
- **FloRast → Zonal statistics (bounded memory)**: adds the fields `_count`, `_sum`, `_mean`,
  `_min`, `_max` and `_stdev` to a copy of the polygon layer.

By default they run in a separate process. (The algorithm names in QGIS are currently shown in
Spanish.)

## Building

Requirements: Rust ≥ 1.95 and, for the Python wheel, `maturin` ≥ 1.16.

```
cargo test --workspace
.\crates\florast-py\build_wheel.ps1 -Maturin <maturin.exe> -Python <python.exe> -Out <folder>
```

## Documentation

| Document | Contents |
|---|---|
| [docs/en/USER_GUIDE.md](docs/en/USER_GUIDE.md) | User guide for the Python library, with every command |
| [docs/en/FLORAST_AND_GDAL.md](docs/en/FLORAST_AND_GDAL.md) | What FloRast is for and how it compares with GDAL |
| [docs/DESIGN.md](docs/DESIGN.md) | Design and decision log per phase (Spanish only) |
| [docs/STABILITY.md](docs/STABILITY.md) | Stability tests (memory, cancellation, QGIS) with measured results (Spanish only) |
| [docs/BENCHMARKS.md](docs/BENCHMARKS.md) | Performance measurements (Spanish only) |

## Community contributions

The repository is public and accepts code contributions: fork it, create a branch and open a pull
request against `main`. For bugs and ideas, open an [issue](https://github.com/Felipe-Flores-creator/FloRast/issues).
Steps and conditions are in [CONTRIBUTING.en.md](CONTRIBUTING.en.md).

## Author and support

FloRast is created and maintained by **Felipe Flores**, founder and developer, who is responsible
for all of its support and maintenance. Contact: felipe.ignacio.geo@gmail.com

## License

[FloRast free non-commercial use and commercial license 1.2](LICENSE) (in Spanish). An
[English translation](LICENSE.en.md) is provided for convenience only; **the Spanish text in
`LICENSE` is the only legally binding version**. In short:

- **Free** for personal, educational and research use, for non-profit organisations, public
  institutions, internal use within companies (even to produce analyses or reports that are sold)
  and in open-source software under an OSI-approved license.
- **A paid commercial license is required** to include FloRast in a program, product or service
  (including SaaS or an API) offered to third parties for profit.
- **You may not** modify it, create derivative works, sell it or repackage it, except to propose
  changes to the official repository (see [CONTRIBUTING.en.md](CONTRIBUTING.en.md)).
- **In commercial use** you must include the attribution: *"This product uses FloRast, developed by
  Felipe Flores Cuadra (founder and developer)."*
- **Commercial licenses and voluntary contributions**: write to felipe.ignacio.geo@gmail.com.

The **QGIS plugin** (`qgis/` folder) is separate and is released under the **GPL version 2 or
later** ([qgis/LICENSE](qgis/LICENSE)), as required by the official QGIS plugin repository. The
third-party libraries used by FloRast keep their own licenses.
