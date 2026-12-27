# FloRast

**English** | [Español](README.es.md)

A Python library, written in Rust, for processing satellite and drone imagery **within a memory limit you choose**.
It needs neither GDAL nor PyTorch, and it plugs into QGIS without freezing or crashing the application.

FloRast searches a STAC catalog for Sentinel-2 scenes, reads them piece by piece from the cloud
(COG), reprojects them to a common grid (even across UTM zones), computes a spectral index with a
cloud mask and summarises it over time (median, mean, percentiles…). Everything runs block by
block, within a fixed memory limit and with millisecond cancellation.

It also does **zonal statistics, drone orthomosaic mosaicking, LiDAR (LAS/LAZ) to DSM and DTM, Sentinel-2
super-resolution and GeoAI**: tree detection, image segmentation and training of your own models.

> **How is it different from GDAL? When should you use one or the other?** See
> [docs/en/FLORAST_AND_GDAL.md](docs/en/FLORAST_AND_GDAL.md).

Status: **0.0.7, under development**. Tested on Windows 11 with QGIS 4.4. Python package on PyPI:
`pip install florast` (64-bit Windows).

## Open project, continuously updated

- **See the tests:** [FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas) is a public repository with real data, images of the results,
  the code to repeat them and their limits (in Spanish).
- **Contribute:** fork the repository, create a branch and open a pull request. How to:
  [CONTRIBUTING.en.md](https://github.com/Felipe-Flores-creator/FloRast/blob/main/CONTRIBUTING.en.md). Bugs and ideas: [issues](https://github.com/Felipe-Flores-creator/FloRast/issues).
- **Follow the changes:** FloRast is in active development; what is new in each version is listed under
  [releases](https://github.com/Felipe-Flores-creator/FloRast/releases).

## What it is for

| You need | Use |
|---|---|
| Cloud-free Sentinel-2 NDVI, NDWI, NBR or EVI for an area and dates | `florast.composite` |
| Raster statistics per polygon (farms, paddocks, watersheds) | `florast.zonal_stats` |
| To merge drone orthophotos or elevation models | `florast.mosaic` |
| LiDAR (LAS/LAZ) to DSM or DTM | `florast.lidar_to_raster` |
| Sentinel-2 enhanced to 10, 5 or 2.5 m | `florast.super_resolve` |
| To detect or count trees in aerial photos | `florast.detect_trees` |
| To classify pixels with your own model (crowns, burned area, crops) | `florast.train_segmenter` and `florast.segment` |
| To classify land cover from a few samples of each class (Random Forest or SVM) | `florast.train_classifier` and `florast.segment` |
| To draw labels on an image, in the browser | `florast.label_segmentation` and `florast.label_detection` |
| To detect your own objects in aerial photos | `florast.train_detector` and `florast.detect_objects` |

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

### Sentinel-2 super-resolution (machine learning)

You choose the resolution (10, 5 or 2.5 m) and the memory; the network works by blocks within the limit.

```python
region = dict(bbox=(-71.10, -34.45, -70.99, -34.36), datetime="2026-01-01T00:00:00Z/2026-02-28T23:59:59Z")
engine = florast.Engine(memory_mib=256)

florast.super_resolve("field_10m.tif", resolution=10, engine=engine, **region).result()  # all ten bands at 10 m
florast.super_resolve("field_5m.tif", resolution=5, engine=engine, **region).result()    # all ten bands at 5 m

# High-resolution indices, one per band (5 m unless resolution is given).
florast.super_resolve("fire_5m.tif", index=["nbr", "ndmi"], engine=engine, **region).result()
florast.super_resolve("ndvi_5m.tif", index="ndvi", engine=engine, **region).result()
```

No graphics card or PyTorch needed. The 5 m and 10 m networks were retrained for FloRast on 36 real scenes.
Measured on areas they never saw, against ordinary (cubic) enlargement: 20 m bands to 10 m, **60 to 62 % less
error**; NBR at 5 m, **21 to 36 % less**; NDVI at 5 m, **9 to 22 % less**. At 2.5 m (red, green, blue and near
infrared only) the gain is 0 to 4 %. The added detail is an estimate, not a measurement: the average of each
original pixel is preserved.

### GeoAI: label, train, segment and detect

The whole workflow inside FloRast, in Rust and on the CPU: **no PyTorch, no GDAL and no graphics card**.

```python
# 1. Label by hand in a browser panel: polygons (label_segmentation) or boxes (label_detection).
florast.label_segmentation("ortho.tif", "crowns.geojson", ["crown"]).result()
#    Or let FloRast propose the crowns, to correct them in that panel (class_property="class") or in QGIS.
florast.detect_trees("ortho.tif", "deepforest.safetensors", "crowns.geojson", shape="ellipse").result()

# 2. Train on your own images and polygons, then segment another image.
florast.train_segmenter([("ortho.tif", "crowns.geojson")], "crowns.safetensors").result()
florast.segment("other_ortho.tif", "crowns.safetensors", "crown_classes.tif").result()

# 3. Or adapt the detector to your objects (pines, palms, plants…) and use it.
florast.train_detector([("ortho.tif", "pines.geojson")], "pines.safetensors",
                       "deepforest.safetensors").result()
florast.detect_objects("other_ortho.tif", "pines.safetensors", "pines.geojson").result()

# 4. Or classify pixels with Random Forest or SVM: a few samples of each class are enough, and it trains in minutes or less.
florast.train_classifier([("sentinel2.tif", "samples.geojson")], "landcover.safetensors",
                         class_property="class").result()
florast.segment("sentinel2.tif", "landcover.safetensors", "landcover.tif").result()
```

![Burned area in Penco and Concepción, Chile, segmented with FloRast](https://raw.githubusercontent.com/Felipe-Flores-creator/FloRast_pruebas/main/resultados/area_quemada_penco/2_penco_lirquen.png)

*Penco and Concepción wildfire (Chile, January 2026): a network trained with FloRast on another fire and applied
here to Sentinel-2. IoU of 0.66 against the Copernicus map; a dNBR threshold gives 0.65.*

Adapting the detector with 160 photos raised the trees found from 26 % to 62 % on 60 photos from flights it never saw,
but 8 out of 10 boxes did not match a labelled tree (default threshold): review them, or raise `score_thresh`.

Random Forest and SVM do not always win: on real data, the linear SVM beat the network on tree crowns (IoU of 0.50 against
0.45), but on the fire both lost to a dNBR threshold (0.61 at best, against 0.65). See
[test 10](https://github.com/Felipe-Flores-creator/FloRast_pruebas/tree/main/pruebas/10_modelos_clasicos) (in Spanish).

The DeepForest weights (MIT license, about 130 MB) are downloaded separately: see the
[user guide](https://github.com/Felipe-Flores-creator/FloRast/blob/main/docs/en/USER_GUIDE.md). Training on a CPU is
slow, and with little data the gain can be small. Tests on real data, with their limits:
[FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas).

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
Steps and conditions are in [CONTRIBUTING.en.md](CONTRIBUTING.en.md), how to build and test in the
[developer guide](docs/en/DEVELOPER_GUIDE.md), who decides in [GOVERNANCE.md](GOVERNANCE.md), and
the behaviour we expect in the [code of conduct](CODE_OF_CONDUCT.md).

## Author and support

FloRast is created and maintained by **Felipe Flores Cuadra**, founder and developer, who is responsible
for all of its support and maintenance. Contact: felipe.ignacio.geo@gmail.com

## License

FloRast is released under the **[MIT](LICENSE)** license, the same as GDAL. You may use, modify,
distribute and sell it, including inside commercial and closed-source products.

**The condition is attribution:** every copy of FloRast, or product that includes it, must keep the
notice *"Copyright (c) 2026 Felipe Flores Cuadra"* and the license text. To mention it in documents,
credits or publications:

> This product uses FloRast, developed by Felipe Flores Cuadra.

It comes without warranty. Third-party components keep their own licenses ([THIRD_PARTY.md](THIRD_PARTY.md)).

Versions 0.0.1 to 0.0.3 were published under the previous license; MIT applies from 0.0.4 on.

The **QGIS plugin** (`qgis/` folder) is separate and is released under the **GPL version 2 or later**
([qgis/LICENSE](qgis/LICENSE)), as required by the official QGIS plugin repository.
