# What is FloRast, why use it, and how does it differ from GDAL and other tools?

[Español](../FLORAST_Y_GDAL.md) | **English**

This document first explains, in plain words, what FloRast is, where it does better and what it is
for; then it compares it with GDAL point by point. It always separates what was **measured** in
this project (with its source) from what is **design or estimation**.

Status: version 0.0.5, under development (phases 0 to 5 of 6, plus the vector part). Tested on
Windows 11 with QGIS 4.4.0 (GDAL 3.13.3).

The source documents cited below (`DESIGN.md`, `STABILITY.md`, `BENCHMARKS.md`) are in Spanish.

---

## 1. In plain words

**What it is.** FloRast is a program (an "engine") that processes large satellite images. It is
used from Python or from QGIS, as one more algorithm in the Processing Toolbox.

**Where the name comes from.** FloRast joins two words: **Flor** (Spanish for *flower*) and
**Rast**, from *raster* (an image made of pixels, little squares that each hold a value). The idea
comes from **photosynthesis**: a flower takes in sunlight and turns it into the energy it needs to
live. FloRast does something similar: it takes the light measured by satellites, stored in raster
images, and turns it into **useful information**: indices such as NDVI, cloud-free maps and
statistics per property. And there is a coincidence: NDVI, the index FloRast computes most, is used
precisely to measure how active vegetation is, that is, how much photosynthesis it is doing.

**How it does it: petal by petal.** The usual way to process a satellite image is to put the whole
thing on the table (the computer's memory) and then work; if it does not fit, everything falls over
(the program closes or the computer slows to a crawl). FloRast works on it in parts, like the
petals of a flower: it takes **one petal at a time** (a block of 512 × 512 pixels), processes it,
stores the result and lets it go. Before starting, the user says how much table there is (for
example, 256 MB) and FloRast **never uses more than that**, whether the image is small or the size
of a whole region.

**What it does today:**

1. Searches an online catalog (STAC) for Sentinel-2 images by region and dates.
2. Reads from the cloud only the pieces it needs (it does not download whole scenes).
3. Puts them on the same grid, even if they come from different UTM zones.
4. Computes an index (NDVI, NDWI, NBR, EVI), removes clouds and summarises it over time (for
   example, the summer median).
5. Clips to a polygon (a farm, a municipality, a watershed).
6. Computes per-polygon statistics (mean, minimum, maximum… of the NDVI of each paddock).
7. Joins rasters into a mosaic, for example the tiles of a drone orthomosaic.
8. Turns LiDAR point clouds (LAS/LAZ) into surface or terrain models.

All of this **without GDAL**: FloRast is written in Rust and does not depend on C libraries. It
reads and writes GeoTIFF/COG, which GDAL, QGIS, ArcGIS and any GIS open normally.

## 2. Where does it do better?

Compared with GDAL, QGIS and odc-stac, FloRast stands out in **six specific aspects**, each backed
by a measurement:

| Aspect | In plain words | What was measured |
|---|---|---|
| **1. Memory** | It never uses more memory than it is given, even as the area grows | Medium region with a 256 MiB limit: real peak of **217.5 MiB**. The same computation with a GDAL + NumPy script would need **more than 3 GB** (estimate) |
| **2. QGIS does not freeze or crash** | The heavy work runs separately; the map stays responsive and, if the engine failed, QGIS stays open | QGIS lag while computing: **3 ms** (same as idle). When the engine was killed by force, QGIS kept working |
| **3. Instant cancellation** | The "Cancel" button really works, at any stage | **37–60 ms** from QGIS, without leaving half-written files |
| **4. All in one step** | Search, read, reproject, remove clouds, compute and summarise: a single call | 296 scenes, 2 UTM zones, 3 bands per scene → a single algorithm |
| **5. Same result as GDAL** | No need to choose between saving memory and accuracy | Composite: **100 % bit-for-bit identical** to GDAL + NumPy. Zonal statistics: **301/301 polygons identical** to GDAL + NumPy and **294/294** (valid) to QGIS |
| **6. No GDAL needed** | Installs as an 8 MB Python package, with no C libraries | Works in a Python without GDAL; in QGIS it coexists with QGIS's GDAL |

**And it is fast, too.** Statistics for 301 polygons: FloRast **0.14 s** inside QGIS, versus
**2.58 s** for the native QGIS algorithm and 2.3 s for GDAL + NumPy. Drone orthomosaic: **1.4 s**
versus 8.4 s. Single runs on the same machine: take them as a guide (details in section 4).

## 3. The tests: small, medium and large

The same task at three sizes: the **cloud-free median NDVI for summer 2025-26**, with Sentinel-2
images read from the cloud, on a laptop with 8 GB of RAM. The area grows **almost 200 times** and
FloRast's memory **never exceeds the limit** it is given.

| Test | Area | Scenes | Limit | Real memory | Time | Compared result |
|---|---|---|---|---|---|---|
| Small | 756 × 689 px (0.5 Mpx) | 46 | 256 MiB | **139 MiB** | 77 s | **100 % bit-for-bit identical** to GDAL + NumPy and to odc-stac |
| Medium | 2856 × 3411 px (9.7 Mpx) | 92 | 256 MiB | **217.5 MiB** | 21 min | Mask identical to odc-stac; in the checked area, equal to GDAL + NumPy in 260,901 of 260,902 pixels |
| Large | 9463 × 10776 px (102 Mpx) | 146 | 1 GiB | **911 MiB** | 38.5 min | Identical mask and **99.998 %** of pixels equal in an area already compared with GDAL |

### The large one: half of the O'Higgins Region in 38 minutes with 1 GB

The median NDVI for summer 2025-26 over the **western half of Chile's O'Higgins Region**
(91 × 105 km, **102 million pixels**, 146 Sentinel-2 scenes, two UTM zones), read from the cloud,
took **38.5 minutes** on a laptop with a 1 GB limit: actual memory use reached 911 MB and never
exceeded the limit. An area of that output that had already been compared against GDAL gave the
same mask and 99.998 % identical pixels.

### You choose memory and speed

```python
engine = florast.Engine(profile="ahorro")       # "saver": 256 MB and 2 cores, leaves the computer free
engine = florast.Engine(profile="equilibrado")  # "balanced", the default
engine = florast.Engine(profile="rapido")       # "fast": more memory so the same data is not downloaded twice
engine = florast.Engine(memory_mib=1024, threads=4)   # or exact numbers
```

More memory means fewer repeated downloads and less time. Measured on the same area: with 512 MB
it took 117 s and downloaded 2.5 GB; with 1 GB, 64 s and 0.6 GB, with the same pixel-for-pixel
result.

### Drone imagery too

FloRast reads drone orthomosaics stored as GeoTIFF with JPEG compression, the usual format on
OpenAerialMap. Tested with a sugarcane field in Uberaba, Brazil (99 million pixels at 9.4 cm,
CC-BY 4.0, GJS Consultoria e Projetos): statistics for 105 plots of 100 × 100 m in **1.4 s with
128 MB**; the same computation with GDAL + NumPy took 8.4 s and loaded ≈ 1 GB. The pixel count per
plot is identical; the mean differs by at most 0.24 %, because each program decompresses JPEG with
slightly different rounding (92.5 % of values come out identical).

If the orthomosaic comes **split into tiles**, `florast.mosaic` joins them within the memory limit.
Measured with 4 RGBA tiles of 6000 × 6000 pixels (549 MiB uncompressed): with a 64 MiB limit the
process added 57 to 62 MiB and took 13 s, with a result identical to `gdalwarp`.

### And LiDAR point clouds

`florast.lidar_to_raster` summarises LAS/LAZ points per cell (maximum, minimum, mean, count or
density). With 4 million points and a 16 MiB limit it used 5.7 MiB; the result matches PDAL (except
for points exactly on the line between two cells, which each program assigns differently). It uses 8
bytes of temporary disk per point. Tested almost only with synthetic clouds.

## 4. FloRast versus other tools

FloRast was compared against the tools used today for the same job: **GDAL + NumPy** (the classic
Python script), **odc-stac** (one of the most widely used Python libraries for loading images from
STAC catalogs) and the **native QGIS algorithms**. All figures come from the project's tests
(`BENCHMARKS.md`, `STABILITY.md`, `DESIGN.md`).

### What each one offers

| | FloRast | GDAL + NumPy (script) | odc-stac + xarray | Native QGIS |
|---|---|---|---|---|
| Works without GDAL | **Yes** | No | No (uses rasterio, which uses GDAL) | No |
| Temporal composite from a STAC catalog in a single call | **Yes** | No: search, clip each band, stack and compute, in your own script | Loads in one call; the median is computed separately with xarray | No, not without plugins |
| Total memory limit set by the user | **Yes**: images, computation, polygons and results | No: only GDAL's cache | No total limit | No: only GDAL's cache |
| Protects the calling program (runs in another process) | **Yes** (isolated mode) | GDAL's tools do; scripts do not | No: runs inside your program | No: runs inside QGIS |
| Installation | **`pip install florast`**: one 8.5 MB package, no dependencies | C libraries (PROJ, libtiff, curl…) plus NumPy | pip with rasterio, xarray, dask and more packages | QGIS installer |

### Temporal composite: same result, with a fraction of the memory

| Medium region (9.7 Mpx, 92 scenes) | FloRast | GDAL + NumPy | odc-stac |
|---|---|---|---|
| Memory | **217.5 MiB real** (256 MiB limit) | More than 3 GB in arrays alone (estimate) | No total limit |
| Result | **Reference** | Equal to FloRast (checked area: 260,901 of 260,902 pixels) | Identical mask; 99.48 % of pixels equal |
| Steps for the user | **1 call** | Own multi-step script | Load + compute with xarray |

The small difference with odc-stac in the medium region is not in FloRast: it was traced to how
odc-stac resamples some bands, and there FloRast matches GDAL. In the small region, all three give
exactly the same result.

### Per-polygon statistics: up to 23 times faster, with the same result

| 2300 × 1700 px, 301 polygons | FloRast | GDAL + NumPy | Native QGIS |
|---|---|---|---|
| Time | **0.10 s** in Python · **0.14 s** inside QGIS | 2.3 s | 2.58 s |
| Result | **Reference** (64 MiB limit) | **301/301 identical** | **294/294 valid identical**; the only different one is an invalid polygon |

In short: **23 times** faster than GDAL + NumPy and **18 times** faster than native QGIS for
per-polygon statistics; with the drone orthomosaic, **6 times** faster than GDAL + NumPy and with
**8 times** less memory (1.4 s with a 128 MB limit, versus 8.4 s and about 1 GB). Times from a
single run on the same machine, with the files already on disk: take them as a guide.

### Stability: QGIS stays responsive

| Measured inside QGIS 4.4 | FloRast | Criterion |
|---|---|---|
| Map lag while computing | **3 ms** (same as idle) | under 100 ms |
| Cancel | **37–60 ms**, no half-written files | under 1 s |
| Killing the compute process by force | **QGIS stays open** and the algorithm works again | QGIS alive |
| 12 runs in a row | **QGIS memory does not grow** | no growth |

## 5. What would it be useful for?

For any job that combines **many images over time** or **large areas** on an ordinary computer,
for example an 8 GB laptop:

| Who | What for | How |
|---|---|---|
| Agriculture | Crop vigour of each paddock over the summer | Median NDVI clipped to the farm, and statistics per paddock |
| Wildfires | Fire severity per municipality or property | NBR before and after; zonal statistics of the difference |
| Water resources | Water surface in reservoirs and wetlands | Monthly NDWI; pixel count per polygon |
| Forestry and conservation | Monitoring vegetation in protected areas | Seasonal composites and statistics per unit |
| Consultancies and municipalities | Region-wide reports without servers or expensive hardware | The same workflow on a laptop, with bounded memory |
| QGIS plugin developers | Heavy computation without risking the user's session | Isolated mode: the engine runs in another process |
| Servers and cloud notebooks | Processing without installing GDAL | `pip install` of a package with no C dependencies |

Complete example, "summer NDVI per paddock", in two calls:

```python
import florast

florast.composite(aoi="farm.geojson",
                  datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
                  output="ndvi_summer.tif").result()
florast.zonal_stats("ndvi_summer.tif", "paddocks.geojson", "ndvi_by_paddock.csv").result()
```

In QGIS: **FloRast → Composición temporal** (temporal composite, with the farm layer as the region)
and then **FloRast → Estadísticas zonales (memoria acotada)** (zonal statistics, bounded memory).

---

# Technical comparison with GDAL

## 6. The problem

A real example from the project (the "flagship case"): the cloud-free median NDVI for summer
2025-2026 (December to February) over Chile's O'Higgins Region.

- The search in the Earth Search STAC catalog returns **296** Sentinel-2 **scenes**.
- The region falls in **two UTM zones** (18S and 19S): everything must be reprojected to a common
  grid.
- Each scene comes with several separate bands (red, near infrared, SCL scene classification to
  mask clouds), as COG files on Amazon S3.
- Each 10 m band weighs about 240 MB uncompressed; reading everything would be on the order of
  130 GB (phase 0 estimate, `DESIGN.md` §3).

With the usual tools there are two paths, and both have costs:

1. **Tool by tool in QGIS** (download, `gdalwarp`, raster calculator, cell statistics): dozens of
   manual steps and many intermediate files.
2. **A Python script with GDAL and NumPy** (like the one this project uses as a reference,
   `tests/reference/compare_emblematic.py`): it works, but it loads each day's full arrays into
   memory. If the area grows, memory grows with it, and the script runs inside the Python process
   that calls it (in the QGIS console, inside QGIS).

FloRast does the whole workflow in **a single call**, block by block, with bounded memory:

```python
import florast

job = florast.composite(
    bbox=(-72.04, -34.52, -71.96, -34.46),               # west, south, east, north
    datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
    output="ndvi_median.tif",
    engine=florast.Engine(memory_mib=256),               # never uses more than 256 MiB
)
while not job.wait(0.5):          # the call above returned immediately
    print(job.progress())         # stage, fraction, time left
print(job.result())               # or job.cancel() at any time
```

In QGIS, the same is in the Processing Toolbox as **FloRast → Composición temporal de índice
espectral (Sentinel-2)**.

## 7. Comparison with GDAL, point by point

### 7.1 What each one is

| | GDAL | FloRast |
|---|---|---|
| What it is | General library for reading, writing and transforming geospatial data | Engine for one specific workflow: STAC → COG in the cloud → reprojection and mosaic → block computation → COG |
| Raster formats | 138 drivers in GDAL 3.13.3 (measured in the QGIS 4.4 installation) | Reads GeoTIFF/COG with Deflate, LZW, ZSTD and JPEG; writes COG |
| Language | C and C++, with many C dependencies (PROJ, libtiff, curl…) | Rust, no mandatory C dependencies |
| Maturity | Decades of use; the foundation of QGIS, ArcGIS, R and geospatial Python | Version 0.0.5, under development |
| STAC search | Yes: `STACIT` and `STACTA` drivers (present in GDAL 3.13.3) | Yes, its own minimal one (paginated search, with retries) |
| Temporal composite (per-pixel median, percentiles over time) | Not as a built-in operation: put together with NumPy, xarray or manual steps | Yes, built in and block by block |

Conclusion: for converting formats, clipping, reprojecting a file or any general operation, **GDAL
is the right tool**. FloRast targets work on many cloud scenes combined over time.

### 7.2 Memory

| | GDAL (+ NumPy) | FloRast |
|---|---|---|
| What is limited | GDAL's block cache (`GDAL_CACHEMAX`). On this machine the default is 395 MiB, 5 % of RAM (measured) | **Everything**: tiles read, intermediate blocks, reprojection, output waiting to be written |
| The script's NumPy arrays | No limit: the script decides | No full arrays: work is done block by block (512×512 by default) |
| If it does not fit | The operating system or `malloc` fail; the process may die | Waits for memory to be freed (*backpressure*). If a single block does not fit, it says so **before starting**, with a clear message |

Example with numbers. Medium region of the flagship case: 2,856 × 3,411 pixels, 20 days with data.

- **GDAL + NumPy reference script** (estimate, not a measurement): it keeps one `float64` array per
  day (78 MB each). Stacking the 20 days for `nanmedian` copies the whole series: **more than
  3 GB** in those arrays alone. The full O'Higgins Region (about 19,000 × 13,000 pixels) would need
  on the order of 2 GB **per day**: it does not fit on an 8 GB machine without splitting the work by
  hand.
- **FloRast** (measured, `STABILITY.md` phase 4): the same region with a 256 MiB budget, **real
  memory peak 217.5 MiB**. The size of the region does not change the cost per block, only the
  time.

Splitting the work into blocks can also be done with GDAL and your own script (or with dask). That
is exactly what FloRast automates: it computes how much memory each block needs, including reads
from several reprojected scenes, and does not launch a block if it does not fit.

### 7.3 Stability inside QGIS

To be fair to GDAL: **the GDAL tools in the QGIS Processing Toolbox already run in a separate
process**. QGIS launches `gdalwarp`, `gdal_translate`, etc. as external programs
(`QgsBlockingProcess`, in QGIS 4.4's `gdalprovider/gdal_utils.py`). If one crashes, QGIS reports
"Process was unexpectedly terminated" and keeps working, and they can be cancelled.

The differences show up in two other cases:

| Situation | With GDAL | With FloRast |
|---|---|---|
| A multi-step workflow (dozens of scenes, several bands, index, mask, median) | Each step is a separate tool, or a Python script that runs **inside** the QGIS process (console, Processing script, plugin) | A single task. By default it runs in a separate worker process (`florast-worker`); it can also run inside QGIS without freezing it |
| Memory during the workflow | That of each tool, plus the script's arrays | A single budget for the whole workflow |
| A native crash inside an in-process script | Can close QGIS | In isolated mode only the worker dies. In-process, Rust errors become Python exceptions and never cross over as a crash |
| Cancelling | GDAL tools can be cancelled; a running `numpy.nanmedian` cannot | At any stage (search, open, read, compute), in milliseconds |
| The calling thread (if it is the UI thread, QGIS freezes) | The script holds the thread that runs it until it finishes; running it in the background (`QgsTask`) is up to whoever writes it | The call returns immediately; all work runs in its own threads with Python's GIL released (measured: another Python thread is delayed by 1 ms at p99) |

Measured in QGIS 4.4 (`STABILITY.md`, phase 5), with the map moving and simulated clicks while
FloRast computes:

| Test | Result |
|---|---|
| QGIS event loop lag (what feels like "frozen") | p99 of 3.1 to 3.4 ms and maximum of 7.4 ms, same as idle (criterion: p99 < 100 ms) |
| Cancelling from Processing | 37–60 ms, no half-written files |
| Killing the worker process by force | QGIS keeps working and shows a clear error; the algorithm works again afterwards |
| 12 runs in a row in the same session | QGIS memory does not grow |

### 7.4 Accuracy: does it give the same as GDAL?

Yes, and it was checked against GDAL at every step (`DESIGN.md` §10 sexies):

| Comparison | Measured result |
|---|---|
| Reprojection versus `gdalwarp -et 0` (exact transformation), scene from zone 18 to 19, 4.2 Mpx | Identical mask. Bilinear and cubic: 99.99 % identical, differences of **1 DN** (rounding). Nearest neighbour: 7 different pixels, all **ties** less than 3·10⁻⁶ px from the border between two pixels |
| Mosaic of two UTM zones versus `gdalwarp` | Same as above: identical mask, 1 DN differences |
| Full flagship case (756×689 px subregion, 46 scenes, 4 MGRS tiles) versus GDAL + NumPy | **100 % bit-for-bit identical** (520,884 / 520,884 pixels) |
| The same subregion versus odc-stac (another reference tool) | **100 % bit-for-bit identical** |

Two details:

- Against `gdalwarp` **with its default approximation** (`-et 0.125`) it matches less, because the
  two tools approximate the reprojection differently (both within 0.125 pixels). That is why the
  comparison is made against the exact transformation.
- FloRast reprojects with `proj-core`, a Rust library, not with PROJ (GDAL's). In cases of an exact
  tie they may pick the neighbouring pixel; that is the cause of those few different pixels with
  nearest neighbour.

### 7.5 Speed

**There is no formal speed comparison with GDAL yet**: it is part of phase 6. What has been
measured so far (`BENCHMARKS.md`):

- NDVI of a full Sentinel-2 scene (10,980 × 10,980) from disk: 28 s with 1 thread and about 6.5 s
  with 15 threads. 76 % of the time is spent compressing the output.
- With very small memory budgets, FloRast is **deliberately slow**: in the medium region with
  256 MiB it took 21 minutes, 1,188 s of which were waits to stay within memory. odc-stac did the
  same in 148 s, but with no memory limit. It is not a fair comparison.
- With more memory the cache avoids downloading the same tile twice: on a 2094×1077 px area, from
  117 s and 2.5 GB (512 MiB) to 64 s and 0.6 GB (1 GiB). The western half of O'Higgins (102 Mpx)
  took 38.5 min with 1 GiB.

### 7.6 Polygons: clipping and zonal statistics

| | GDAL / QGIS | FloRast |
|---|---|---|
| Vector formats | Dozens (OGR): GeoPackage, shapefile, GeoJSON… | GeoJSON (lon/lat or with an EPSG code). In QGIS, any layer is converted automatically |
| Clipping by polygon | `gdalwarp -cutline`, a separate step | Part of the composite (`aoi`): no intermediate file |
| Zonal statistics | `QgsZonalStatistics` in QGIS; with GDAL, rasterise plus NumPy | `zonal_stats`: a single block-by-block pass, only over the part of the raster covered by the polygons |
| Memory | That of the raster being read (with NumPy, the full array) | Blocks within the limit; geometries and results reserved in the same budget (at most ¼) |
| Statistics | QGIS also has median, majority, variety… | Count, sum, mean, min, max and standard deviation (those computable in constant memory) |

Accuracy (measured, `STABILITY.md`, "Parte vectorial"): same pixel-centre rule as
`gdal_rasterize`. 301/301 polygons identical to GDAL + NumPy (in UTM and in lon/lat). 294/294 valid
polygons identical to the native QGIS algorithm. The only different case is an invalid
(self-intersecting) polygon, where QGIS (GEOS) and GDAL resolve it differently, and FloRast matches
GDAL.

## 8. When to use each one

| I need to… | Use |
|---|---|
| Convert, clip, reproject or compress a raster | GDAL (`gdal_translate`, `gdalwarp`) |
| Work with formats other than GeoTIFF/COG (HDF, NetCDF, JPEG2000, ECW, MrSID…) | GDAL |
| An index or temporal composite of many Sentinel-2 scenes from a STAC catalog | FloRast |
| Process large areas on a low-RAM machine without splitting the work by hand | FloRast |
| Run a heavy process from the QGIS console or a plugin without risking the session | FloRast (isolated mode) |
| Per-polygon statistics on a large raster, with bounded memory | FloRast |
| Per-polygon median or majority, or polygons in formats other than GeoJSON outside QGIS | GDAL / QGIS |
| An environment where GDAL cannot or should not be installed | FloRast |
| The most proven and stable tool in the ecosystem | GDAL |

The two complement each other: FloRast's output is a normal COG, which GDAL and QGIS open like any
other raster.

## 9. What it does not do yet

- Only one tested data source: Sentinel-2 L2A from Earth Search (`sentinel-2-c1-l2a`).
- Two algorithms in QGIS (temporal composite and zonal statistics). Index on local layers is
  still missing; mosaicking and LiDAR are available from Python only.
- Polygons in GeoJSON only; no per-polygon median or percentiles.
- Orthomosaics: it does not read GeoTIFFs with bands stored separately or apply internal masks (it
  warns); mosaics are not colour-balanced; JPEG gives rounding differences with GDAL (≤ 4 of 255, 92.5 % identical).
- If a tile cannot be read after all retries, the job fails with a clear error instead of skipping
  that scene.
- With very small memory limits it is deliberately slower: in the medium region, with 256 MiB, it
  took 21 min, versus 148 s for odc-stac with no memory limit. With more memory it downloads less
  and finishes sooner (64 s instead of 117 s in the test area).
- 64-bit Windows only.

## 10. Further reading

- [`README.en.md`](../../README.en.md): installation and first use.
- [`USER_GUIDE.md`](USER_GUIDE.md): user guide for the Python library, with every command.
- `docs/DESIGN.md`: design and decision log for each phase (Spanish).
- `docs/STABILITY.md`: stability tests with measured results (Spanish).
- `docs/BENCHMARKS.md`: performance measurements (Spanish).
