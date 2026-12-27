# FloRast Python user guide

[Español](../GUIA_DE_USO.md) | **English**

This guide explains how to use FloRast as a **Python library**: from a script, the Python console
or a notebook (Jupyter, VS Code), without QGIS. It covers **every command** in the library, with
its options, and ready-to-copy recipes.

FloRast version: 0.0.6. All examples in this guide were tested with the package installed with
`pip` in a clean environment. Mosaic, LiDAR and striped GeoTIFFs need version 0.0.3 or later.

---

## 1. Before you start

### What you need

- 64-bit Windows (tested on Windows 11).
- Python 3.10 or newer (from python.org, Anaconda or another distribution).
- Internet access, only for satellite image composites (`florast.composite`). Per-polygon
  statistics on files stored on your own computer do not need it.
- You do **not** need GDAL or any other library: FloRast ships everything inside the package.

### Installation

We recommend installing FloRast in a **virtual environment**: a folder with its own Python for the
project, kept separate from other programs. Open **PowerShell** in your project folder and type,
one line at a time:

```
python -m venv florast-env
.\florast-env\Scripts\Activate.ps1
python -m pip install florast
```

The first line creates the environment, the second activates it (`(florast-env)` appears at the
start of the line) and the third installs FloRast. To check that it is installed:

```
python -c "import florast; print(florast.__version__)"
```

It should print the version number, for example `0.0.6`.

Other useful commands:

| To | Command |
|---|---|
| Activate the environment again (every time you open PowerShell) | `.\florast-env\Scripts\Activate.ps1` |
| Upgrade FloRast to the latest version | `python -m pip install --upgrade florast` |
| Show the installed version | `python -m pip show florast` |
| Uninstall | `python -m pip uninstall florast` |
| Leave the environment | `deactivate` |

If PowerShell refuses to activate the environment ("running scripts is disabled on this system"),
run `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned` once and try again. You can also skip
activation and call its Python directly: `.\florast-env\Scripts\python.exe my_script.py`.

### Where to type the commands

There are three ways, and you type the same code in all of them:

1. **A script.** Write the code in a file, for example `ndvi.py`, and run it from PowerShell with
   `python ndvi.py`. This is the recommended way for repeated work.
2. **The Python console.** Type `python` in PowerShell and then the commands, one by one. Useful
   for trying things out. Exit with `exit()`.
3. **A notebook** (Jupyter, JupyterLab or VS Code). Choose the Python of the `florast-env`
   environment as the interpreter.

---

## 2. The key idea: every command returns a job

FloRast **never keeps your program waiting**. The processing functions (`composite` and
`zonal_stats`) return immediately and give you a **job** (`Job`) that runs in the background. With
that job you can:

| Command | What it does |
|---|---|
| `job.result()` | Waits for it to finish and returns the result. If it failed, raises the error |
| `job.wait(0.5)` | Waits at most 0.5 seconds. Returns `True` if it has finished |
| `job.progress()` | Shows the progress at that moment, without waiting |
| `job.cancel()` | Stops it in less than a second and deletes the half-written file |

The shortest form is to ask for the result straight away:

```python
import florast

florast.zonal_stats("ndvi.tif", "paddocks.geojson", "result.csv").result()
```

And the form with on-screen progress:

```python
job = florast.zonal_stats("ndvi.tif", "paddocks.geojson", "result.csv")
while not job.wait(0.5):          # every half second…
    print(job.progress())         # …show the progress
print(job.result())               # at the end, the result
```

---

## 3. First complete example: summer NDVI per paddock

This script searches for the summer Sentinel-2 images, computes the cloud-free median NDVI clipped
to the farm, and then the mean NDVI of each paddock. It needs two GeoJSON files: the farm boundary
and the paddocks (in QGIS: right-click the layer → Export → Save Features As… → GeoJSON format).

```python
import florast

# 1. Cloud-free median NDVI for the summer, clipped to the farm
job = florast.composite(
    aoi="farm.geojson",
    datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
    output="ndvi_summer.tif",
)
while not job.wait(1):
    p = job.progress()
    print(f"{p['stage']}: {p['fraction']:.0%}")
print("Done:", job.result()["path"])

# 2. Statistics per paddock
florast.zonal_stats("ndvi_summer.tif", "paddocks.geojson", "ndvi_by_paddock.csv").result()

# 3. Read the table
for row in florast.read_zonal_csv("ndvi_by_paddock.csv"):
    print(row["fid"], row["_mean"])
```

The result is two files: `ndvi_summer.tif`, which opens in QGIS, ArcGIS or any GIS, and
`ndvi_by_paddock.csv`, which opens in Excel, QGIS or pandas.

---

## 4. All commands

### 4.1 `florast.composite`: temporal composite of an index

Searches a STAC catalog for Sentinel-2 images, reads only the pieces it needs from the cloud,
merges them on a common grid, computes the index with clouds removed and summarises it over time.
Writes a GeoTIFF (COG). Returns a `Job`.

```python
job = florast.composite(bbox=None, datetime=None, output=None, *, aoi=None, index="ndvi",
                        statistic="median", max_cloud=None, scl_exclude=None, utm_zone=None,
                        resolution=10.0, catalog=None, collection=None, skip_failed=False,
                        tile_size=512, deflate_level=6, engine=None, on_progress=None)
```

| Option | Default | What it is |
|---|---|---|
| `bbox` | — | Rectangle of the area: `(west, south, east, north)` in degrees (longitude, latitude). Give `bbox` **or** `aoi`, not both |
| `aoi` | — | Polygon of the area, a GeoJSON file. The output covers its bounding rectangle and is no-data outside the polygon |
| `datetime` | required | Date range: `"2025-12-01T00:00:00Z/2026-02-28T23:59:59Z"` (start/end, in UTC) |
| `output` | required | Path of the output GeoTIFF, for example `"ndvi.tif"` |
| `index` | `"ndvi"` | Index: `"ndvi"` (vegetation), `"ndwi"` (water), `"nbr"` (burned area), `"evi"` (dense vegetation), `"gndvi"`, `"savi"`, `"ndre"`, `"ndmi"`, `"mndwi"`, `"ndbi"` (see 4.11) |
| `statistic` | `"median"` | Summary over time: `"median"`, `"mean"`, `"min"`, `"max"`, `"count"` (number of valid dates) or a percentile `"p10"`, `"p90"`… (from `p0` to `p100`) |
| `max_cloud` | no limit | Discards scenes with more than this cloud percentage, for example `30` |
| `scl_exclude` | `(0, 1, 3, 8, 9, 10)` | Classes of the Sentinel-2 SCL layer treated as no data: no data, saturated, cloud shadow, clouds and cirrus. `[]` = no cloud mask |
| `utm_zone` | that of the centre | UTM zone of the output grid (1 to 60) |
| `resolution` | `10.0` | Output pixel size, in metres |
| `catalog` | Earth Search | STAC catalog URL (`https://earth-search.aws.element84.com/v1`) |
| `collection` | `"sentinel-2-c1-l2a"` | Catalog collection |
| `skip_failed` | `False` | `True`: if a scene cannot be read, skip it and note it in the warnings instead of stopping |
| `tile_size` | `512` | Tile size of the output GeoTIFF |
| `deflate_level` | `6` | Output compression, from `0` (uncompressed) to `9` (maximum) |
| `engine` | shared engine | A `florast.Engine` to set memory and cores (see 4.4) |
| `on_progress` | — | A function that receives the progress (see recipe 5.3) |

The output has **one band**, type **Float32**, "no data" = **NaN**, in **UTM WGS 84** coordinates
(EPSG 327xx in the southern hemisphere, 326xx in the northern).

### 4.2 `florast.zonal_stats`: per-polygon statistics

Summarises one band of a raster within each polygon of a GeoJSON file and writes a CSV with one row
per polygon. Reads only the part of the raster the polygons touch. Returns a `Job`.

```python
job = florast.zonal_stats(raster, zones, output, *, band=1, block_size=512, engine=None,
                          on_progress=None)
```

| Option | Default | What it is |
|---|---|---|
| `raster` | required | GeoTIFF (tiled or striped) or COG: local path or `https://…` URL. Compression: none, Deflate, LZW, ZSTD or JPEG |
| `zones` | required | GeoJSON file with polygons or multipolygons |
| `output` | required | Path of the output CSV |
| `band` | `1` | Band number, counting from 1 |
| `block_size` | `512` | Size of the read blocks, in pixels |
| `engine` | shared engine | A `florast.Engine` (see 4.4) |
| `on_progress` | — | A function that receives the progress (see recipe 5.3) |

CSV columns:

| Column | What it is |
|---|---|
| `fid` | Index of the polygon in the file, from 0 |
| (attributes) | The attributes of each polygon, as they come in the GeoJSON |
| `_count` | Valid pixels inside the polygon |
| `_sum`, `_mean` | Sum and mean |
| `_min`, `_max` | Minimum and maximum |
| `_stdev` | Standard deviation (population, like QGIS) |

A pixel counts if its **centre** falls inside the polygon, the same rule as `gdal_rasterize`. If a
polygon has no valid pixels, its statistics are left empty.

### 4.3 `florast.read_zonal_csv`: reading the CSV

```python
rows = florast.read_zonal_csv("ndvi_by_paddock.csv")
```

Returns a list with one dictionary per polygon. `_count` comes as an integer and `_sum`, `_mean`,
`_min`, `_max` and `_stdev` as floats (or `None` if the polygon has no valid pixels). Attributes are
left as text. For example:

```
{'fid': '0', 'name': 'North Paddock', '_count': 10974, '_sum': 5046.87, '_mean': 0.4598,
 '_min': 0.0763, '_max': 0.8849, '_stdev': 0.1547}
```

pandas works too: `pandas.read_csv("ndvi_by_paddock.csv")`.

### 4.4 `florast.Engine`: memory and cores

The engine decides **how much memory** and **how many cores** of the computer FloRast uses. If you
give none, a shared engine with the `"equilibrado"` (balanced) profile is used.

```python
engine = florast.Engine(memory_mib=None, threads=None, cache_fraction=None, profile=None)
florast.composite(..., engine=engine)
```

| Option | What it is |
|---|---|
| `profile` | Simple way to choose: `"ahorro"`, `"equilibrado"` (default) or `"rapido"` |
| `memory_mib` | Memory limit in MiB (1024 = 1 GB). FloRast never uses more |
| `threads` | Compute cores |
| `cache_fraction` | Share of the memory kept so the same thing is not downloaded twice, from 0 to 1 |

The profile names are Spanish words and must be passed exactly as written:

| Profile | Meaning | Memory | Cores | For |
|---|---|---|---|---|
| `"ahorro"` | saver | 256 MiB | 2 | Leaving the computer free while it works. The slowest |
| `"equilibrado"` | balanced | half of the available RAM | all but one | Normal use |
| `"rapido"` | fast | half of the available RAM | all but one | Large composites from the cloud: keeps more pieces and downloads less |

Explicit numbers override the profile: `florast.Engine(profile="ahorro", memory_mib=512)` uses
512 MiB and 2 cores.

What you can query on the engine:

| Command | What it returns |
|---|---|
| `engine.profile` | The profile it was created with |
| `engine.memory_limit` | The memory limit, in bytes |
| `engine.memory_used` | The memory in use now, in bytes |
| `engine.memory_peak` | The maximum memory used since it was created, in bytes |
| `engine.threads` | The compute cores |
| `engine.cache_bytes` | The memory taken by cached pieces, in bytes |
| `engine.cache_stats` | Read counters: `loads`, `distinct`, `hits`, `misses`, `bytes`, `entries`. `loads / distinct` tells how many times each piece was read (1.0 = none repeated) |
| `engine.clear_cache()` | Empties the cached pieces and frees that memory |

### 4.5 `Job`: the background job

| Command | What it does |
|---|---|
| `job.result()` | Waits for the end and returns a dictionary: `path` (file written), `blocks` (blocks processed), `elapsed` (seconds) and `stages` (seconds per stage). If it failed, raises the error; if it was cancelled, `florast.CancelledError` |
| `job.wait(seconds)` | Waits at most that many seconds (`None` = no limit). `True` if it has finished |
| `job.done` | `True` if it has finished (successfully, with an error or cancelled) |
| `job.progress()` | Current progress, without waiting: `stage`, `fraction` (0 to 1), `blocks_done`, `blocks_total`, `elapsed` (seconds) and `eta` (seconds left, or `None`) |
| `job.cancel()` | Asks it to stop. It stops in less than 1 s, frees the memory and deletes the partial output |
| `job.warnings()` | List of warnings, for example scenes skipped with `skip_failed=True` |
| `job.report()` | What FloRast found out while preparing the job (see below) |

`job.report()` for a composite: `items` (scenes found), `days` (dates used), `epsg`, `width` and
`height` (output size in pixels), `bytes_read` and `requests` (what was downloaded), `warnings` and
`manifest` (list of scenes used, as JSON).

`job.report()` for zonal statistics: `features` (polygons), `features_inside` (polygons touching
the raster), `width` and `height` (raster size), `window` (part read), `vector_bytes` (memory used
by the polygons), `bytes_read`, `requests` and `warnings`.

If the job is deleted without waiting for it (for example `del job`), it is cancelled.

### 4.6 `florast.isolated`: isolated mode

Does the same, but the computation runs in **another process** (`florast-worker.exe`, shipped
inside the package). If that process failed or ran out of memory, your program keeps running and
receives a clear error. Recommended for servers, applications that must not go down and QGIS
plugins.

```python
import florast.isolated

job = florast.isolated.composite(bbox=..., datetime=..., output=..., memory_mib=512, threads=4)
job = florast.isolated.zonal_stats("ndvi.tif", "paddocks.geojson", "result.csv", memory_mib=128)
print(job.result())
```

- Accepts the same options as `florast.composite` and `florast.zonal_stats`, except `engine` and
  `on_progress`. Instead, `memory_mib` and `threads` set the engine of the other process.
- The job has the same commands (`result`, `wait`, `done`, `progress`, `cancel`, `warnings`) plus
  `job.kill()` (terminates the process by force), `job.pid` (process number) and
  `job.spawn_seconds` (how long it took to start).
- `job.result()` also includes `memory_limit`, `memory_peak` (maximum memory used) and `report`.
- If the process dies, `florast.isolated.WorkerError` is raised, with `exit_code` and `stderr`.
- `florast.isolated.worker_path()` shows where the executable is. The `FLORAST_WORKER`
  environment variable lets you use a different one.

### 4.7 Other

| Command | What it is |
|---|---|
| `florast.__version__` or `florast.version()` | Installed version |
| `florast.DEFAULT_SCL_EXCLUDE` | The SCL classes removed by default: `(0, 1, 3, 8, 9, 10)` |
| `help(florast.composite)` | Help for any command, inside Python (currently in Spanish) |

### 4.8 Errors

All FloRast errors are of type `florast.FloRastError`, so a single `except` catches them all. Each
one also has its own type:

| Error | When it happens |
|---|---|
| `florast.InvalidInputError` | An option is not valid: an index that does not exist, missing area, badly written dates… |
| `florast.NotFoundError` | The file or URL does not exist |
| `florast.FileError` | A problem with a local file: GeoJSON missing, no permission, disk full… |
| `florast.NetworkError` | Internet or catalog failure, after retrying several times |
| `florast.CorruptFileError` | A file is damaged or is not what it claims to be |
| `florast.UnsupportedError` | A format FloRast cannot read yet (for example, a TIFF with bands stored separately) |
| `florast.OutOfMemoryError` | The job does not fit in the memory limit. Reported **before starting** |
| `florast.CancelledError` | The job was cancelled |
| `florast.InternalError` | A FloRast bug. Please let the author know |
| `ValueError` | An `Engine` profile that does not exist |

Error messages are currently in Spanish.

### 4.9 `florast.mosaic`: merging several rasters

Merges several GeoTIFFs into one COG. Each block reads only the files that touch it, one at a time:
memory does not grow with the number of files or the size of the mosaic. Returns a `Job`.

```python
job = florast.mosaic(rasters, output, *, method="first", resampling="nearest", epsg=None,
                     resolution=None, bbox=None, nodata=None, tile_size=512, deflate_level=6,
                     engine=None, on_progress=None)
```

| Option | Default | What it is |
|---|---|---|
| `rasters` | required | List of files, local or `https://…`. CRS, resolution and nodata may differ; band count and data type must match |
| `output` | required | Path of the output COG |
| `method` | `"first"` | What is kept where several overlap: `"first"` (first in the list), `"last"`, `"min"` or `"max"` |
| `resampling` | `"nearest"` | For files not aligned with the output grid: `"nearest"`, `"bilinear"` (elevation, reflectance) or `"cubic"` |
| `epsg`, `resolution` | those of the first | Output CRS and pixel size |
| `bbox` | everything | Clip (west, south, east, north) in degrees |
| `nodata` | that of the first file declaring one | Nodata of the output, and of files that declare none. For black borders, use `nodata=0` |

If no file declares nodata, the output uses 0 (NaN for floats), and a valid 0 is stored as 1 so that it
is not mistaken for a gap, as `gdalwarp` does. The alpha channel is honoured: transparent borders do
not cover the neighbouring image. There is no colour balancing or seam blending.

### 4.10 `florast.lidar_to_raster`: point clouds to raster

Summarizes the points of one or more LAS or LAZ files into the cells of a COG. Returns a `Job`.

```python
job = florast.lidar_to_raster(files, output, *, resolution, statistic="max", attribute="z",
                              classes=None, returns="all", epsg=None, bounds=None,
                              tile_size=512, deflate_level=6, engine=None, on_progress=None)
```

| Option | Default | What it is |
|---|---|---|
| `files` | required | List of local `.las` or `.laz` files, all in the same CRS |
| `output` | required | Path of the output COG |
| `resolution` | required | Cell side, in CRS units (metres in UTM) |
| `statistic` | `"max"` | `"max"`, `"min"`, `"mean"`, `"count"` (points per cell) or `"density"` (points per unit area) |
| `attribute` | `"z"` | `"z"` (height) or `"intensity"` |
| `classes` | all but noise | Classes to use, e.g. `[2]` (ground). If not given, 7 and 18 (noise) are dropped |
| `returns` | `"all"` | `"all"`, `"first"` or `"last"` |
| `epsg` | that of the file | CRS, if the file does not declare it |
| `bounds` | everything | Clip (xmin, ymin, xmax, ymax) in the CRS of the files |

- Points flagged as withheld are not used.
- A cell without points is nodata: gaps are not filled. For a terrain model under dense forest, use a
  larger cell.
- It does not classify: for terrain, the file must already have ground points (class 2).
- It uses **temporary disk space** next to the output: 8 bytes per point (8 GB per billion). It is
  always deleted on success, failure or cancellation.
- `job.report()` tells how many points there are of each class.

### 4.11 `florast.super_resolve`: Sentinel-2 super-resolution

Refines the resolution with pre-trained neural networks, shipped with the package. Needs version 0.0.5 or later (5 m and own networks).

```python
job = florast.super_resolve(output, *, resolution=None, index=None, bbox=None, datetime=None,
                            bands=None, max_cloud=None, scale=None, offset=None, catalog=None, collection=None,
                            tile_size=512, deflate_level=6, engine=None, on_progress=None)
```

| `resolution` | Input | Output |
|---|---|---|
| `10` (default without `index`) | the ten 10 m and 20 m bands | B02, B03, B04, B05, B06, B07, B08, B8A, B11, B12 at 10 m. The four 10 m bands are unchanged |
| `5` (default with `index`) | the ten bands | the ten, in the same order, at 5 m. With an index that only uses B02, B03, B04 or B08, those four are enough |
| `2.5` | B04, B03, B02 and B08 | the same four, in that order, at 2.5 m |

Input is given in one of two ways:

- With `bbox` and `datetime`: uses the least cloudy scene that covers the whole region. `job.report()` tells
  which one (`scene`, `datetime`, `cloud_cover`). `max_cloud` limits cloudiness.
- With `bands`: your own files or URLs, from the same scene. `bbox` crops them.

```python
florast.super_resolve("plot_2m5.tif", resolution=2.5, bands={
    "B04": "T19HCB_B04_10m.tif", "B03": "T19HCB_B03_10m.tif",
    "B02": "T19HCB_B02_10m.tif", "B08": ("all.tif", 4),        # (file, band number)
}).result()
```

**High-resolution indices.** With `index`, the output is indices computed from the refined bands (f32, NaN for
no data): one name, or a list to get one per band, in that order. All of them come at 10 and 5 m (5 m without
`resolution`); those marked in the right column, also at 2.5 m.

| `index` | Formula | Use | Also at 2.5 m? |
|---|---|---|---|
| `"ndvi"` | (B08 − B04) / (B08 + B04) | vegetation | yes |
| `"gndvi"` | (B08 − B03) / (B08 + B03) | chlorophyll | yes |
| `"savi"` | 1.5 · (B08 − B04) / (B08 + B04 + 0.5) | vegetation with visible soil | yes |
| `"evi"` | 2.5 · (B08 − B04) / (B08 + 6 · B04 − 7.5 · B02 + 1) | dense vegetation | yes |
| `"ndwi"` | (B03 − B08) / (B03 + B08) | water | yes |
| `"nbr"` | (B08 − B12) / (B08 + B12) | burned area | no |
| `"ndmi"` | (B08 − B11) / (B08 + B11) | vegetation moisture | no |
| `"ndre"` | (B08 − B05) / (B08 + B05) | vigour in dense crops | no |
| `"mndwi"` | (B03 − B11) / (B03 + B11) | water near urban areas | no |
| `"ndbi"` | (B11 − B08) / (B11 + B08) | built-up areas | no |

```python
florast.super_resolve("ndvi_5m.tif", index="ndvi", bbox=..., datetime=...).result()
florast.super_resolve("fire_10m.tif", index=["nbr", "ndmi"], resolution=10, bbox=..., datetime=...).result()
```

**How much it improves**, against ordinary enlargement (cubic interpolation), on areas the network did not see
in training. Real images are degraded and compared with the originals (see `docs/STABILITY.md`):

| Product | Less error than ordinary enlargement |
|---|---|
| 20 m bands to 10 m | **60 to 62 %** |
| NBR, NDMI and the other SWIR indices, at 10 m | **44 to 72 %** |
| NBR at 5 m | **21 to 36 %** |
| NDVI at 5 m | **9 to 22 %** |
| Red, green, blue and near infrared at 2.5 m | 0 to 4 % |

At 2.5 m the image looks sharper but carries little new information, and in cities the NDVI may come out
**worse** than enlarged. To measure, prefer 5 or 10 m.

Keep in mind:

- The added detail is **an estimate by the network, not a measurement**. It helps to see edges better and
  to work with every band at 10 m; not to measure objects Sentinel-2 cannot see.
- The average of the fine pixels inside each original pixel is the original value: zonal statistics do
  not change for the bands. For indices the average may vary slightly, because they are ratios.
- It is only valid for original Sentinel-2 bands in their UTM projection, not for a drone or an already
  computed NDVI: for a fine NDVI, give the bands and use `index`.
- The scale is read from the file. If it is not declared, 0.0001 is assumed and `job.warnings()` says so;
  `scale` and `offset` set it by hand.
- It does not remove clouds.
- **Memory:** the network works by blocks within the `Engine` limit. 128 MiB are enough for 2.5 m or an NDVI at
  5 m, and 256 MiB for 10 m or all ten bands at 5 m, whatever the size of the image.

### 4.12 `florast.segment`: classify every pixel with a model

Applies a segmentation model (a U-Net) to a whole raster and writes a COG with the class of each pixel.
The model is a `.safetensors` file that carries everything it needs: bands, normalisation and class
names. Train it with `florast.train_segmenter` (see 4.14) or with PyTorch
(`tools/ml-ref/unet.py` writes the same format). It also applies the models of `florast.train_classifier` (see 4.17).

```python
print(florast.model_info("crowns.safetensors"))
job = florast.segment("ortho.tif", "crowns.safetensors", "crown_classes.tif")
job.result()
```

| Parameter | What it is |
|---|---|
| `raster` | Input raster (COG or tiled GeoTIFF, local or `http(s)://`) |
| `model` | FloRast `.safetensors` model |
| `output` | Output COG: class `0, 1, …` per pixel, 255 where there is no data |
| `tile`, `overlap` | Working tile and overlap; default the model's or 256, and 1/8 of the tile |
| `probabilities=True` | One probability band per class instead of the class |

- It works in overlapping tiles blended with smooth weights so seams do not show. The result is
  **the same for any block size**, and memory stays within the `Engine`.
- `florast.model_info` reads only the file header, not the weights.

### 4.13 `florast.detect_trees`: detect trees with DeepForest

Runs the DeepForest tree detector (RetinaNet ResNet-50, `weecology/deepforest-tree` weights, MIT
licence) **in Rust, without PyTorch**. Download the weights once (about 130 MB) from
`https://huggingface.co/weecology/deepforest-tree/resolve/main/model.safetensors`.

```python
det = florast.detect_trees("ortho_10cm.tif", "model.safetensors", "trees.geojson")
while not det.wait(1):
    print(det.progress())      # {'done': patches done, 'total': patches}
boxes = det.result()           # [{'x0', 'y0', 'x1', 'y1', 'score', 'class'}, ...]
```

| Parameter | Default | What it is |
|---|---|---|
| `output` | none | GeoJSON with one rectangle per tree, in the raster's coordinates |
| `score_thresh` | 0.1 | Minimum score (DeepForest's) |
| `patch`, `patch_overlap` | the model's or 400, and 0.05 | Patches the photo is walked in, as DeepForest's `predict_tile` |
| `use_nodata` | `False` | Honour the raster's nodata value (see below) |
| `shape` | `"box"` | `"ellipse"` draws one ellipse per tree in the GeoJSON, closer to a crown |

- It returns a `DetectJob`, used like `Job`: `progress()`, `cancel()`, `done`, `wait()`
  and `result()`.
- The photo must be 8-bit RGB (bands 1, 2, 3) and high resolution (DeepForest was trained at 10 cm).
- By default **the nodata value is ignored**, as DeepForest does: in 8-bit photos it is often 255, which
  is also white.
- Memory: about 130 MB for the weights and about 300 MB of working memory per patch.
- The comparison with the original DeepForest on real photos is test 05 in
  [FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas).

### 4.14 `florast.train_segmenter`: train a model on your own data

Trains a U-Net on your images and polygons, on the CPU and without PyTorch. The saved file works directly
with `florast.segment`. Needs version 0.0.6 or later.

**To label without leaving FloRast**, use `florast.label_segmentation` (see 4.16).

**Labelling in QGIS:**

1. Open the image and create a polygon layer in the **same coordinate system**, with a text attribute for
   the class, for example `kind`.
2. Draw every object in a **complete** area: anything without a polygon is learnt as background, so an
   unmarked tree teaches the network that it is not a tree. If you labelled only part, clip the image to it.
3. Export the layer as GeoJSON, in the image's coordinate system.

**For trees, do not start from scratch:** FloRast proposes the crowns and you only correct them in QGIS
(delete, move, add the missing ones). Each ellipse has the attribute `class`, passed as `class_property="class"`:

```python
florast.detect_trees("ortho.tif", "model.safetensors", "crowns.geojson", shape="ellipse").result()
```

```python
t = florast.train_segmenter([("ortho.tif", "crowns.geojson")], "crowns.safetensors",
                            class_property="kind", epochs=30)
while not t.wait(5):
    p = t.progress()
    print(p["stage"], f"{p['fraction']:.0%}", p["epochs"][-1:])
r = t.result()
print(r["test"])      # {'fondo': {'iou': …}, 'crown': {'iou': …, 'precision': …, 'recall': …}}

florast.segment("other_ortho.tif", "crowns.safetensors", "crown_classes.tif").result()
```

| Parameter | Default | What it is |
|---|---|---|
| `images` | required | List of `(raster, labels)`, or of `(raster, labels, "train")` with `"train"`, `"val"` or `"test"` in all of them |
| `output` | required | `.safetensors` model |
| `class_property` | none | Attribute holding the class. Without it there is one class, `"objeto"`. Class 0 is always `"fondo"` (background) |
| `epochs`, `lr`, `batch` | 20, 0.001, 4 | Passes over the data, initial learning rate and chips per step |
| `chip`, `stride` | 128, half | Side of the chips and distance between them, in pixels |
| `block` | 4 × `chip` | Side of the blocks shared out between training, validation and test |
| `val_fraction`, `test_fraction` | 0.2 and 0.2 | Share of blocks for validation and test |
| `keep_unlabeled` | 1.0 | Fraction of chips without polygons used for training |
| `class_weights` | all 1 | Weight of each class, background first: `[1, 3]` makes missing an object cost more |
| `base`, `depth` | 16, 3 | Size of the plain U-Net |
| `resnet` | none | `18` or `34`: use a ResNet encoder; larger and slower |
| `init` | none | FloRast model of the same shape and classes to keep training, or a pre-trained encoder with `resnet` |
| `seed` | 0 | Same seed, same split of the data and same initial weights (up to 0.0.6, only the split) |

- **The `test` metrics come from areas the network did not see.** A small image may not have enough blocks,
  and FloRast says so: add images or lower `block`.
- The model from the epoch with the best validation is kept, and it is saved as training goes: if you cancel
  with `t.cancel()`, the best one so far remains.
- Memory comes from the `Engine`. If the batch does not fit, it fails before starting and tells you the
  largest batch that does.
- **It is slow on a CPU**: with 12 photos of 400 × 400 pixels, 40 epochs took 61 minutes on a 4-core server.
- **Do not expect miracles from little data**: in that same test (04 in
  [FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas)) the network only narrowly beat a simple greenness index.

### 4.15 `florast.train_detector`: train a detector on your own data

Adapts the tree detector to your objects (pines, palms, plants…) using your photos and polygons. It starts from the
DeepForest weights (see 4.13) or another FloRast detector, and works with `florast.detect_objects`, the same function
as `detect_trees`. Needs version 0.0.6 or later.

```python
t = florast.train_detector([("ortho.tif", "pines.geojson")], "pines.safetensors", "model.safetensors",
                           class_property="kind", epochs=10)
r = t.result()
print(r["test_before"])   # the original detector on your test photos
print(r["test"])          # yours: {'map': …, 'precision': …, 'recall': …, 'objects': …, 'detected': …}

florast.detect_objects("other_ortho.tif", "pines.safetensors", "pines_found.geojson").result()
```

| Parameter | Default | What it is |
|---|---|---|
| `images`, `output`, `class_property` | — | As in `train_segmenter` (4.14). There is no `"fondo"` class |
| `init` | required | DeepForest weights or a FloRast detector |
| `chip`, `stride`, `block` | 400, half, 2 × `chip` | Chips, distance between them and split blocks, in pixels |
| `min_size` | 800 | Side each chip is enlarged to. Less is faster but loses small objects |
| `epochs`, `lr` | 10, 0.0001 | Passes over the data and initial learning rate |
| `iou` | 0.5 | How well a box must fit to count as a hit when measuring |
| `val_fraction`, `test_fraction`, `keep_unlabeled`, `seed` | as in 4.14 | How the data is split |

- Photos must be 8-bit RGB. The bounding rectangle of each polygon is used.
- **It compares before and after** in areas it did not see. If no epoch improves on the starting model, that model is
  saved and `epoch` is 0.
- Only the part that locates and classifies is adjusted; the feature extractor stays fixed. That is why it fits on a
  CPU, but it will not suit images very different from an aerial colour photo.
- **What to expect** (test 06 in [FloRast_pruebas](https://github.com/Felipe-Flores-creator/FloRast_pruebas)): with 160
  photos of 40 × 40 m and 5 epochs, on 60 photos from flights it never saw, it found 442 of 708 trees; DeepForest without
  tuning, 183. But it also drew 1,745 boxes that match no labelled tree (998 before). Raise `score_thresh` for fewer
  extra boxes, at the cost of missing some trees. It took 3 hours on a GitHub server, without a graphics card.

### 4.16 `florast.label_segmentation` and `florast.label_detection`: label by hand

They open a panel in the browser to draw the training labels on the image: **polygons** for segmentation and
**boxes** for detection. The panel's text is in Spanish. They need a version later than 0.0.6.

```python
r = florast.label_segmentation("ortho.tif", "crowns.geojson", ["pine", "weed"]).result()
florast.train_segmenter([("ortho.tif", r["output"])], "crowns.safetensors",
                        class_property=r["class_property"]).result()

r = florast.label_detection("ortho.tif", "pines.geojson", ["pine"]).result()
florast.train_detector([("ortho.tif", r["output"])], "pines.safetensors", "model.safetensors",
                       class_property=r["class_property"]).result()
```

The same from the terminal, without writing code:

```
python -m florast label-segmentation ortho.tif crowns.geojson --classes pine,weed
python -m florast label-detection ortho.tif pines.geojson --classes pine
```

| Parameter | Default | What it is |
|---|---|---|
| `raster` | required | GeoTIFF or COG, local or `http(s)://`, with an EPSG code |
| `output` | `<image>_etiquetas.geojson` | Where labels are saved. If it exists, it is opened for correction |
| `classes` | `"objeto"` | Class names. More can be added in the panel |
| `class_property` | `"clase"` | GeoJSON attribute that holds the class |
| `bands` | `(1, 2, 3)` | Bands shown as red, green and blue, from 1. They can be changed in the panel |
| `open_browser` | `True` | With `False` the browser is not opened: the address is in `.url` |

**In the panel:**

- **Polygon:** click by click, then double click or Enter to close; or drag to draw freehand.
  **Box:** drag from one corner to the other.
- The wheel zooms; the right button moves the image. Keys `1` to `9`: class. `D`, `S` and `M`: draw, select and
  move. `Delete` removes, `Ctrl+Z` undoes.
- A selected shape can be moved, given another class, or corrected point by point.

**Good to know:**

- **It saves by itself** as you draw. When correcting an existing file, the original is kept next to it as `.bak`.
- The function returns at once with a `LabelSession`; `result()` waits until you press «Terminar» (finish) and returns
  `output`, `class_property`, `objects` and `classes`.
- The image is read in parts, so mosaics and large scenes work. If the file has no overviews (those written by FloRast
  do not), the full view takes longer to appear the first time.
- Nothing leaves your computer: the panel only listens on `127.0.0.1`.
- **Anything you leave unmarked is learnt as background.** Labelling part of a large mosaic is not enough: clip the
  image to the area you labelled completely.
- To correct what `detect_trees` proposes, use `class_property="class"`.

### 4.17 `florast.train_classifier`: Random Forest and SVM

Classifies each pixel from **a few samples of each class**, without a neural network. It trains in seconds or a few
minutes, and the model is applied with the same `florast.segment` (4.12). It needs a version later than 0.0.6.

```python
t = florast.train_classifier([("sentinel2.tif", "samples.geojson")], "landcover.safetensors",
                             class_property="class", indices=[(8, 4), (3, 8)])
r = t.result()
print(r["test"])          # {'forest': {'iou': …, 'f1': …}, 'water': …}
print(r["importance"])    # which variables weighed most (Random Forest only)
print(r["warnings"])

florast.segment("sentinel2.tif", "landcover.safetensors", "landcover.tif").result()
```

**Which one to use.** In [test 10](https://github.com/Felipe-Flores-creator/FloRast_pruebas/tree/main/pruebas/10_modelos_clasicos),
with real data and default options, none of them always won:

| Case | Random Forest | RBF SVM | Linear SVM | U-Net | Simple method |
|---|---|---|---|---|---|
| Land cover, 11 classes, Sentinel-2 (accuracy) | **64 %** | 57 % | 56 % | not tested | 51 % (nearest mean) |
| Tree crowns, aerial photo (IoU) | 0.35 | 0.40 | **0.50** | 0.45 | 0.42 (ExG greenness) |
| Burned area, Sentinel-2 (IoU) | 0.61 | 0.59 | 0.52 | **0.66** | 0.65 (dNBR) |

- **Several land covers in a satellite image:** start with Random Forest. Scarce classes, or classes that look alike,
  came out badly.
- **Objects in drone or aerial photos:** also try `model="svm", kernel="linear"` with `texture_radius`.
- **If an index already separates what you are looking for** (burned area, water), a threshold may be enough: for the fire it
  beat all three.
- **An RBF SVM with many classes is very slow to apply:** 48 minutes for 18 million pixels, against 3 minutes for Random
  Forest and 5 seconds for the linear one.
- Training is quick: try all three with `val_fraction=0.2` and compare `r["val"]`. Keep `r["test"]` to measure the one you chose.

| Parameter | Default | What it is |
|---|---|---|
| `images`, `output`, `class_property` | — | As in `train_segmenter` (4.14) |
| `model` | `"random_forest"` | Or `"svm"` |
| `unlabeled` | `"ignore"` | Areas without a polygon are not used. With `"background"` they are the `"fondo"` class, and whole areas must be labelled |
| `indices` | none | Indices added to the bands: `(8, 4)` is (b8 − b4) / (b8 + b4), with the file's bands counted from 1; `"exg"` is the greenness of an RGB photo |
| `texture_radius` | none | Adds the mean and deviation around each pixel: `[2, 6]` uses radii of 2 and 6 pixels |
| `samples_per_class` | 5,000 (2,000 with RBF) | Maximum training pixels per class |
| `class_weights` | all 1 | Weight of each class |
| `trees`, `max_depth`, `min_leaf` | 100, no limit, 1 | Random Forest only |
| `kernel`, `c`, `gamma` | `"rbf"`, 1, 1 / number of variables | SVM only. `gamma` only with `"rbf"` |
| `block` | depends on the image | Side of the blocks shared out between training, validation and test |
| `val_fraction`, `test_fraction` | 0 (0.2 with SVM), 0.2 | Share of the blocks for validation and test. The SVM uses validation to compute probabilities |
| `seed` | 0 | Same seed, same model |

- **Spread the samples over the whole image.** If they are all together, there are not enough to separate training from test.
- Each pixel is decided on its own, so the map looks more speckled than with a network.
- Indices assume bands without an offset. Sentinel-2 L2A products since 2022, and older ones reprocessed
  in Collection 1, add 1,000 to each value: subtract it first.

---

## 5. Recipes

### 5.1 NDVI of a rectangle

```python
import florast

florast.composite(
    bbox=(-72.04, -34.52, -71.96, -34.46),          # west, south, east, north
    datetime="2026-01-01T00:00:00Z/2026-01-31T23:59:59Z",
    output="ndvi_january.tif",
).result()
```

### 5.2 Another index, another summary and fewer clouds

```python
florast.composite(
    aoi="wetland.geojson",
    datetime="2025-06-01T00:00:00Z/2025-08-31T23:59:59Z",
    output="water_winter.tif",
    index="ndwi",          # water
    statistic="p90",       # 90th percentile instead of the median
    max_cloud=40,          # discards scenes with more than 40 % clouds
    resolution=20,         # 20 m pixels: a file 4 times smaller
).result()
```

### 5.3 Showing progress and cancelling with Ctrl+C

`job.result()` cannot be interrupted with Ctrl+C while it waits. To be able to cancel from the
terminal, wait with `job.wait()` in a loop:

```python
import florast

job = florast.composite(aoi="farm.geojson",
                        datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
                        output="ndvi_summer.tif")
try:
    while not job.wait(1):
        p = job.progress()
        eta = f", {p['eta']:.0f} s left" if p["eta"] else ""
        print(f"{p['stage']}: {p['fraction']:.0%}{eta}")
    print(job.result())
except KeyboardInterrupt:
    job.cancel()
    print("Cancelled")
```

Another way: pass a function in `on_progress`. FloRast calls it at most 10 times per second:

```python
def show(p):
    print(f"{p['stage']}: {p['fraction']:.0%}")

florast.zonal_stats("ndvi.tif", "paddocks.geojson", "result.csv", on_progress=show).result()
```

### 5.4 One map per month

```python
import florast

months = {"december": ("2025-12-01", "2025-12-31"),
          "january": ("2026-01-01", "2026-01-31"),
          "february": ("2026-02-01", "2026-02-28")}
engine = florast.Engine(profile="rapido")
for name, (start, end) in months.items():
    florast.composite(aoi="farm.geojson",
                      datetime=f"{start}T00:00:00Z/{end}T23:59:59Z",
                      output=f"ndvi_{name}.tif", engine=engine).result()
    print("Done", name)
```

### 5.5 Wildfire: NBR before and after, per property

FloRast produces the NBR for each period and the statistics per property; the difference is
computed in Python from the two tables:

```python
import florast

periods = {"before": "2025-12-01T00:00:00Z/2025-12-31T23:59:59Z",
           "after": "2026-02-15T00:00:00Z/2026-03-15T23:59:59Z"}
for name, dates in periods.items():
    florast.composite(aoi="fire_area.geojson", datetime=dates, index="nbr",
                      output=f"nbr_{name}.tif").result()
    florast.zonal_stats(f"nbr_{name}.tif", "properties.geojson", f"nbr_{name}.csv").result()

before = florast.read_zonal_csv("nbr_before.csv")
after = florast.read_zonal_csv("nbr_after.csv")
for b, a in zip(before, after):
    if b["_mean"] is not None and a["_mean"] is not None:
        print(b["fid"], "dNBR =", round(b["_mean"] - a["_mean"], 3))
```

For reference, on the USGS scale a dNBR above 0.27 indicates moderate or high severity.

### 5.6 Statistics on a raster on the internet

FloRast reads a COG directly from an `https://…` URL without downloading the whole file; it only
fetches the part covered by the polygons. This works, for example, for drone orthomosaics published
on OpenAerialMap:

```python
florast.zonal_stats("https://server.example/orthomosaic.tif", "plots.geojson",
                    "plots.csv", band=1).result()
```

### 5.7 Controlling memory

```python
import florast

engine = florast.Engine(memory_mib=512, threads=2)
job = florast.composite(aoi="farm.geojson",
                        datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
                        output="ndvi.tif", engine=engine)
job.result()
print("Peak memory used:", engine.memory_peak // 2**20, "MiB of", engine.memory_limit // 2**20)
s = engine.cache_stats
if s["distinct"]:
    print("Reads per piece:", round(s["loads"] / s["distinct"], 2))
print("Downloaded:", job.report()["bytes_read"] // 2**20, "MiB")
```

With more memory, FloRast downloads the same thing fewer times and finishes sooner; with less, it
takes longer, but it never exceeds the limit.

### 5.8 Catching errors

```python
import florast

try:
    florast.zonal_stats("ndvi.tif", "paddocks.geojson", "result.csv").result()
except florast.FileError as e:
    print("Check the files:", e)
except florast.NetworkError as e:
    print("No connection, try again later:", e)
except florast.FloRastError as e:
    print("Could not do it:", e)
```

### 5.9 Isolated mode in a program that must not go down

```python
import florast.isolated

job = florast.isolated.composite(aoi="farm.geojson",
                                 datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
                                 output="ndvi.tif", memory_mib=512)
try:
    print(job.result())
except florast.isolated.WorkerError as e:
    print("The compute process failed, but this program keeps running:", e.exit_code)
```

### 5.10 Joining the tiles of a drone orthomosaic

Many photogrammetry programs deliver the orthomosaic split into several GeoTIFFs. Join them with the
memory limit you choose:

```python
import glob
import florast

engine = florast.Engine(memory_mib=256)         # RAM FloRast may use
tiles = sorted(glob.glob("drone_delivery/*.tif"))
job = florast.mosaic(tiles, "orthomosaic.tif", engine=engine)
while not job.wait(1):
    print(f"{job.progress()['fraction']:.0%}")
print(job.result(), job.warnings())
```

Measured with 4 RGBA tiles of 6000 × 6000 pixels (549 MiB uncompressed), striped, LZW:

| Limit | Memory added to the process | Time |
|---|---|---|
| 64 MiB | 57 to 62 MiB | 13 s |
| 128 MiB | 98 MiB | 10 s |
| 256 MiB | 155 MiB | 10 s |

The result is identical to `gdalwarp` in all three cases. Keep in mind:

- The tiles must be **georeferenced**. FloRast joins finished orthomosaics; it does not build one from
  the original flight photos (Metashape, Pix4D or OpenDroneMap do that).
- If borders are black instead of transparent, add `nodata=0`.
- If the limit is too small for those files, the job fails with `OutOfMemoryError` and says how much
  memory it needs. Raise the limit; with small strips or tiles, `tile_size=256` also helps.

---

## 6. Formats

| | Format |
|---|---|
| Raster input | GeoTIFF (tiled or striped) or COG, local or `https://`. Compression: none, Deflate, LZW, ZSTD or JPEG |
| Vector input | GeoJSON with polygons or multipolygons, in longitude/latitude (WGS 84) or with its EPSG code in the `crs` member (the one QGIS writes on export) |
| Image catalog | STAC; tested with Sentinel-2 L2A from Earth Search (`sentinel-2-c1-l2a`) |
| LiDAR input | LAS 1.0 to 1.4 and LAZ, local |
| Raster output | COG. Composite: one Float32 band in UTM WGS 84, no data = NaN. Mosaic: the bands and data type of the files. LiDAR: Float32 (count: integer) |
| Statistics output | UTF-8 CSV, one row per polygon |
| Dates | `start/end` range in `YYYY-MM-DDThh:mm:ssZ` format (UTC) |

FloRast writes the output file **at the end and in one go**: if the job fails or is cancelled, no
half-written file is left behind.

---

## 7. What it does not do yet

- 64-bit Windows only.
- From Python there are ten operations: temporal composite, per-polygon statistics, mosaic, LiDAR to
  raster, super-resolution, segmentation, object detection, training of both and reading model files.
  There is no slope, reclassification or raster algebra yet.
- Polygons in GeoJSON only (a shapefile or GeoPackage can be converted in QGIS).
- No per-polygon median or percentiles.
- It does not read GeoTIFFs with bands stored separately (planar), or compressed in strips larger than
  32 MiB each, or other formats (JPEG2000, NetCDF, HDF…). Use GDAL for those.
- Image search has only been tested with Sentinel-2 from Earth Search.
- Isolated mode (`florast.isolated`) does not include mosaic, LiDAR or super-resolution yet.
- LiDAR: no point classification, no gap filling, no LAS/LAZ writing. Mosaic does not apply internal
  GeoTIFF masks (it warns if there is one).

---

## 8. License and contact

FloRast is created and maintained by **Felipe Flores Cuadra**, founder and developer. It is released
under the **MIT** license, the same as GDAL: you may use, modify, distribute and sell it, including in
commercial products. The condition is to keep the copyright notice of Felipe Flores Cuadra and the
license text (`LICENSE` file) in every copy of FloRast or product that includes it.

Contact and voluntary contributions: felipe.ignacio.geo@gmail.com
