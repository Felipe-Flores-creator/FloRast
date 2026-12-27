# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Pruebas de los bindings de Python (sin dependencias fuera de la stdlib).

Uso: python -I -X utf8 tests/test_api.py [carpeta_con_florast]

Si se da la carpeta, se agrega a sys.path (permite probar una wheel
instalada con ``pip install --target`` sin tocar el Python de QGIS).
Necesita red (Earth Search) para las pruebas de cancelación y de GIL.
"""

import json
import os
import struct
import sys
import tempfile
import threading
import time
import unittest

if len(sys.argv) > 1 and os.path.isdir(sys.argv[1]):
    sys.path.insert(0, sys.argv.pop(1))

import florast  # noqa: E402

SUMMER = "2025-12-01T00:00:00Z/2026-02-28T23:59:59Z"
# Región chica que cruza el límite de zonas UTM 18/19 (566×461 px a 10 m).
SMALL = (-72.04, -34.42, -71.98, -34.38)


class Ticker(threading.Thread):
    """Hilo de Python que intenta despertar cada `period` s y anota el mayor
    atraso: si el motor retuviera el GIL, el atraso crecería."""

    def __init__(self, period=0.005):
        super().__init__(daemon=True)
        self.period = period
        self.stop = threading.Event()
        self.gaps = []

    def run(self):
        last = time.perf_counter()
        while not self.stop.is_set():
            time.sleep(self.period)
            now = time.perf_counter()
            self.gaps.append(now - last - self.period)
            last = now

    def summary(self):
        g = sorted(self.gaps)
        if not g:
            return 0.0, 0.0, 0
        return g[int(0.99 * (len(g) - 1))], g[-1], len(g)


class Api(unittest.TestCase):
    def test_exceptions_hierarchy(self):
        for name in [
            "CancelledError",
            "InvalidInputError",
            "UnsupportedError",
            "NetworkError",
            "NotFoundError",
            "CorruptFileError",
            "FileError",
            "OutOfMemoryError",
            "InternalError",
        ]:
            self.assertTrue(issubclass(getattr(florast, name), florast.FloRastError))
        self.assertTrue(issubclass(florast.FloRastError, Exception))

    def test_invalid_parameters_fail_fast(self):
        with self.assertRaises(florast.InvalidInputError):
            florast.composite(SMALL, SUMMER, "x.tif", index="foo")
        with self.assertRaises(florast.InvalidInputError):
            florast.composite(SMALL, SUMMER, "x.tif", statistic="p200").result()

    def test_invalid_bbox_is_a_job_error(self):
        t = time.perf_counter()
        job = florast.composite((10, 0, 5, 1), SUMMER, "x.tif")
        self.assertLess(time.perf_counter() - t, 0.05, "lanzar no debe bloquear")
        with self.assertRaises(florast.InvalidInputError) as cm:
            job.result()
        self.assertIn("bbox", str(cm.exception))
        self.assertTrue(job.done)
        self.assertEqual(job.progress()["stage"], "error")
        # El error se puede pedir otra vez.
        with self.assertRaises(florast.InvalidInputError):
            job.result()

    def test_unreachable_catalog_is_network_error(self):
        job = florast.composite(
            SMALL, SUMMER, "x.tif", catalog="http://127.0.0.1:9/stac"
        )
        with self.assertRaises(florast.NetworkError):
            job.result()

    def test_engine(self):
        e = florast.Engine(memory_mib=64, threads=2)
        self.assertEqual(e.memory_limit, 64 * 1024 * 1024)
        self.assertEqual(e.threads, 2)
        self.assertEqual(e.memory_used, 0)
        self.assertIn("Engine", repr(e))

    def test_profiles(self):
        a = florast.Engine(profile="ahorro")
        self.assertEqual((a.profile, a.memory_limit, a.threads), ("ahorro", 256 << 20, 2))
        r = florast.Engine(profile="Rápido")
        self.assertEqual(r.profile, "rapido")
        self.assertEqual(florast.Engine().profile, "equilibrado")
        # Lo explícito manda sobre el perfil.
        m = florast.Engine(profile="ahorro", memory_mib=128, threads=3)
        self.assertEqual((m.memory_limit, m.threads), (128 << 20, 3))
        with self.assertRaises(ValueError):
            florast.Engine(profile="turbo")


class MosaicAndLidar(unittest.TestCase):
    """Parámetros y errores; los valores se comparan con GDAL y PDAL en
    tests/reference/compare_mosaic_lidar.py."""

    def test_bad_names_fail_fast(self):
        with self.assertRaises(florast.InvalidInputError):
            florast.mosaic(["a.tif"], "x.tif", method="promedio")
        with self.assertRaises(florast.InvalidInputError):
            florast.mosaic(["a.tif"], "x.tif", resampling="foo")
        for kw in [{"statistic": "p90"}, {"attribute": "rojo"}, {"returns": "x"}, {"classes": [300]}]:
            with self.assertRaises(florast.InvalidInputError):
                florast.lidar_to_raster(["a.laz"], "x.tif", resolution=1, **kw)
        # Un texto suelto no es una lista de archivos.
        with self.assertRaises(TypeError):
            florast.mosaic("a.tif", "x.tif")

    def test_missing_or_invalid_files(self):
        tmp = tempfile.mkdtemp()
        out = os.path.join(tmp, "x.tif")
        with self.assertRaises(florast.NotFoundError):
            florast.mosaic([os.path.join(tmp, "no.tif")], out).result()
        with self.assertRaises(florast.NotFoundError):
            florast.lidar_to_raster([os.path.join(tmp, "no.laz")], out, resolution=1).result()
        bad = os.path.join(tmp, "malo.laz")
        with open(bad, "wb") as f:
            f.write(b"x" * 4000)
        with self.assertRaises(florast.CorruptFileError):
            florast.lidar_to_raster([bad], out, resolution=1).result()
        with self.assertRaises(florast.InvalidInputError):
            florast.mosaic([], out).result()
        self.assertEqual(os.listdir(tmp), ["malo.laz"])


class SuperResolution(unittest.TestCase):
    """Parámetros y errores; los valores se prueban en crates/florast-sr."""

    def test_bad_parameters_fail_fast(self):
        for kw in [
            {},
            {"bbox": SMALL},
            {"datetime": SUMMER},
            {"bands": {"B04": "a.tif"}, "datetime": SUMMER},
            {"bands": {"B99": "a.tif"}},
            {"bands": {"B04": "a.tif", "red": "b.tif"}},
            {"bands": {"B04": "a.tif"}, "resolution": 4},
            {"bands": {"B04": "a.tif"}, "index": "ndxx"},
            {"bands": {"B04": "a.tif"}, "index": []},
        ]:
            with self.assertRaises(florast.InvalidInputError, msg=str(kw)):
                florast.super_resolve("x.tif", **kw)

    def test_missing_band_or_file(self):
        job = florast.super_resolve("x.tif", bands={"B04": "a.tif"})
        with self.assertRaises(florast.InvalidInputError) as cm:
            job.result()
        self.assertIn("B03", str(cm.exception))
        four = {b: ("no_existe.tif", i + 1) for i, b in enumerate(["red", "green", "blue", "nir"])}
        with self.assertRaises(florast.NotFoundError):
            florast.super_resolve("x.tif", resolution=2.5, bands=four).result()

    def test_index_defaults_to_five_meters(self):
        four = {b: ("no_existe.tif", i + 1) for i, b in enumerate(["red", "green", "blue", "nir"])}
        # A 5 m, para ndvi bastan las cuatro bandas y solo falla el archivo.
        for index in ("NDVI", ["ndvi", "evi"]):
            with self.assertRaises(florast.NotFoundError):
                florast.super_resolve("x.tif", index=index, bands=four).result()
        # nbr necesita las diez.
        with self.assertRaises(florast.InvalidInputError) as cm:
            florast.super_resolve("x.tif", index=["ndvi", "nbr"], bands=four).result()
        self.assertIn("B05", str(cm.exception))
        with self.assertRaises(florast.InvalidInputError) as cm:
            florast.super_resolve("x.tif", index="nbr", resolution=2.5, bands=four).result()
        self.assertIn("B12", str(cm.exception))


def write_tiff(path, w, h, pixels, bands=1):
    """GeoTIFF mínimo: `bands` bandas uint8 iguales, sin comprimir, píxeles de 1 m, EPSG:32719,
    esquina superior izquierda en (300000, 6000000)."""
    geokeys = (1, 1, 0, 3, 1024, 0, 1, 1, 1025, 0, 1, 1, 3072, 0, 1, 32719)
    pixels = [v for v in pixels for _ in range(bands)]
    tags = [
        (256, "H", (w,)), (257, "H", (h,)), (258, "H", (8,) * bands), (259, "H", (1,)),
        (262, "H", (2 if bands == 3 else 1,)), (273, "I", (8,)), (277, "H", (bands,)),
        (278, "H", (h,)), (279, "I", (len(pixels),)), (33550, "d", (1.0, 1.0, 0.0)),
        (33922, "d", (0.0, 0.0, 0.0, 300000.0, 6000000.0, 0.0)),
        (34735, "H", geokeys),
    ]
    codes = {"H": 3, "I": 4, "d": 12}
    body = bytes(pixels) + b"\0" * (len(pixels) % 2)
    ifd_at = 8 + len(body)
    extra_at = ifd_at + 2 + 12 * len(tags) + 4
    ifd, extra = struct.pack("<H", len(tags)), b""
    for tag, fmt, vals in tags:
        data = struct.pack(f"<{len(vals)}{fmt}", *vals)
        if len(data) > 4:
            value = struct.pack("<I", extra_at + len(extra))
            extra += data
        else:
            value = data.ljust(4, b"\0")
        ifd += struct.pack("<HHI", tag, codes[fmt], len(vals)) + value
    with open(path, "wb") as f:
        f.write(struct.pack("<2sHI", b"II", 42, ifd_at) + body + ifd + bytes(4) + extra)


class GeoIA(unittest.TestCase):
    """Segmentación y detección: errores claros sin modelo (sin red ni pesos)."""

    def test_model_info_missing_file(self):
        with self.assertRaises(florast.FileError):
            florast.model_info("no_existe.safetensors")

    def test_model_info_rejects_non_florast_file(self):
        with tempfile.TemporaryDirectory() as d:
            p = os.path.join(d, "m.safetensors")
            head = b'{"w":{"dtype":"F32","shape":[1],"data_offsets":[0,4]}}'
            with open(p, "wb") as f:
                f.write(len(head).to_bytes(8, "little") + head + bytes(4))
            with self.assertRaises(florast.InvalidInputError):
                florast.model_info(p)

    def test_segment_missing_model_fails_fast(self):
        with self.assertRaises(florast.FileError):
            florast.segment("x.tif", "no_existe.safetensors", "salida.tif")

    def test_detect_trees_is_a_job(self):
        with self.assertRaises(ValueError):
            florast.detect_trees("x.tif", "m.safetensors", shape="circulo")
        det = florast.detect_trees("x.tif", "no_existe.safetensors")
        self.assertTrue(det.wait(30))
        self.assertTrue(det.done)
        self.assertEqual(set(det.progress()), {"done", "total"})
        with self.assertRaises(florast.FileError):
            det.result()

    def _field(self, folder, name, seed, bands=1):
        """Imagen de 64×64 con cuadrados claros, y sus polígonos."""
        import random

        rng = random.Random(seed)
        n = 64
        px = [rng.randint(40, 60) for _ in range(n * n)]
        feats = []
        for r0 in range(4, n, 16):
            for c0 in range(4 + 4 * (seed % 2), n - 8, 16):
                for r in range(r0, r0 + 8):
                    for c in range(c0, c0 + 8):
                        px[r * n + c] = rng.randint(180, 200)
                x, y = 300000 + c0, 6000000 - r0
                ring = [[x, y], [x + 8, y], [x + 8, y - 8], [x, y - 8], [x, y]]
                feats.append({"type": "Feature", "properties": {"tipo": "claro"},
                              "geometry": {"type": "Polygon", "coordinates": [ring]}})
        tif, gj = os.path.join(folder, name + ".tif"), os.path.join(folder, name + ".geojson")
        write_tiff(tif, n, n, px, bands)
        crs = {"type": "name", "properties": {"name": "EPSG:32719"}}
        with open(gj, "w", encoding="utf-8") as f:
            json.dump({"type": "FeatureCollection", "crs": crs, "features": feats}, f)
        return tif, gj

    def _panel(self, s, route, body=None, **headers):
        """Pide algo al panel como lo haría el navegador: `(código, cuerpo)`."""
        import urllib.error
        import urllib.request

        data = None if body is None else json.dumps(body).encode()
        req = urllib.request.Request(s.url + route, data, headers)
        try:
            with urllib.request.urlopen(req, timeout=30) as r:
                return r.status, r.read()
        except urllib.error.HTTPError as e:
            with e:
                return e.code, e.read()

    def test_label_panel(self):
        """Dibujar, guardar, volver a abrir y corregir, sin navegador."""
        with tempfile.TemporaryDirectory() as d:
            tif, _ = self._field(d, "foto", 0, bands=3)
            out = os.path.join(d, "foto_etiquetas.geojson")
            s = florast.label_detection(tif, classes=["pino", "maleza"], open_browser=False)
            self.assertEqual((s.output, s.done), (out, False))
            code, page = self._panel(s, "")
            self.assertEqual(code, 200)
            self.assertIn(b"<canvas", page)
            st = json.loads(self._panel(s, "state")[1])
            self.assertEqual((st["mode"], st["size"], st["classes"]),
                             ("detection", [64, 64], ["pino", "maleza"]))
            code, px = self._panel(s, "tile?z=0&x=0&y=0&b=1,2,3&r=0,255,0,255,0,255")
            self.assertEqual((code, len(px)), (200, 256 * 256 * 4))
            at = (10 * 256 + 10) * 4  # dentro de un cuadrado claro
            self.assertTrue(180 <= px[at] <= 200 and px[at + 3] == 255)
            self.assertEqual(px[70 * 4 + 3], 0)  # fuera de la imagen
            # Sin la clave, o con otro nombre de equipo, no contesta.
            good = s.url
            s.url = good.rsplit("/", 2)[0] + "/otra/"
            self.assertEqual(self._panel(s, "state")[0], 404)
            s.url = good
            self.assertEqual(self._panel(s, "state", Host="malo.example")[0], 404)

            box = [[[[4, 12], [12, 12], [12, 4], [4, 4]]]]
            body = {"client": st["client"], "rev": 2, "classes": ["pino"],
                    "shapes": [{"cls": "pino", "src": None, "parts": box}]}
            self.assertEqual(self._panel(s, "save", body)[0], 200)
            # Un guardado anterior que llega tarde no pisa al nuevo.
            self.assertEqual(self._panel(s, "save", {**body, "rev": 1, "shapes": []})[0], 200)
            with open(out, encoding="utf-8") as f:
                doc = json.load(f)
            self.assertIn("32719", doc["crs"]["properties"]["name"])
            self.assertEqual(doc["features"][0]["properties"], {"clase": "pino"})
            self.assertEqual(doc["features"][0]["geometry"]["coordinates"][0][0],
                             [300004.0, 5999988.0])
            self.assertEqual(self._panel(s, "save", {**body, "client": 0})[0], 409)
            bad = {**body, "rev": 3, "shapes": [{"cls": "", "src": None, "parts": box}]}
            self.assertEqual(self._panel(s, "save", bad)[0], 500)
            self.assertEqual(self._panel(s, "finish", {**body, "rev": 3})[0], 200)
            self.assertEqual(s.result(), {"output": out, "class_property": "clase",
                                          "objects": 1, "classes": {"pino": 1}})
            self.assertFalse(os.path.exists(out + ".bak"))
            # El motor lee lo que escribió el panel, píxel por píxel.
            csv = os.path.join(d, "z.csv")
            florast.zonal_stats(tif, out, csv).result()
            self.assertEqual(florast.read_zonal_csv(csv)[0]["_count"], 64)

    def test_label_panel_corrects_an_existing_file(self):
        with tempfile.TemporaryDirectory() as d:
            tif, gj = self._field(d, "foto", 0)
            with open(gj, encoding="utf-8") as f:
                before = json.load(f)
            before["features"][0]["properties"]["nota"] = "mía"
            before["features"].append({"type": "Feature", "properties": {"nota": "sin área"},
                                       "geometry": None})
            with open(gj, "w", encoding="utf-8") as f:
                json.dump(before, f)
            # Falta el atributo de clase: lo dice, y nombra los que hay.
            with self.assertRaises(florast.InvalidInputError) as cm:
                florast.label_segmentation(tif, gj, open_browser=False)
            self.assertIn("tipo", str(cm.exception))
            s = florast.label_segmentation(tif, gj, class_property="tipo", open_browser=False)
            st = json.loads(self._panel(s, "state")[1])
            n = len(st["shapes"])
            self.assertEqual((n, st["classes"]), (len(before["features"]) - 1, ["claro"]))
            st["shapes"][0]["cls"] = "otro"
            body = {"client": st["client"], "rev": 1, "classes": ["claro", "otro"],
                    "shapes": st["shapes"][:-1]}
            self.assertEqual(self._panel(s, "finish", body)[0], 200)
            self.assertEqual(s.result()["classes"], {"claro": n - 2, "otro": 1})
            with open(gj, encoding="utf-8") as f:
                after = json.load(f)
            self.assertEqual(after["features"][0]["properties"], {"tipo": "otro", "nota": "mía"})
            self.assertEqual(after["features"][1], before["features"][1])
            self.assertIsNone(after["features"][-1]["geometry"])
            with open(gj + ".bak", encoding="utf-8") as f:
                self.assertEqual(json.load(f), before)

    def test_label_panel_rejects_bad_input(self):
        with tempfile.TemporaryDirectory() as d:
            tif, _ = self._field(d, "foto", 0)
            for args, kw in [((os.path.join(d, "no", "x.geojson"),), {}),
                             ((os.path.join(d, "x.shp"),), {}),
                             ((None, ["a", "a"]), {}),
                             ((), {"bands": (1, 2, 3)})]:
                with self.assertRaises(florast.InvalidInputError):
                    florast.label_segmentation(tif, *args, open_browser=False, **kw)
            with self.assertRaises(florast.NotFoundError):
                florast.label_segmentation(os.path.join(d, "no.tif"), open_browser=False)

    def test_train_then_segment(self):
        """Camino completo: entrenar con GeoTIFF y GeoJSON, mirar las métricas
        de prueba, segmentar con el modelo y seguir entrenándolo."""
        with tempfile.TemporaryDirectory() as d:
            engine = florast.Engine(memory_mib=512)
            images = [(*self._field(d, s, i), s) for i, s in enumerate(["train", "val", "test"])]
            model = os.path.join(d, "m.safetensors")
            opts = dict(class_property="tipo", base=4, depth=1, chip=32, stride=16,
                        lr=0.01, engine=engine)
            job = florast.train_segmenter(images, model, epochs=25, **opts)
            r = job.result()
            self.assertTrue(job.done)
            self.assertEqual(r["classes"], ["fondo", "claro"])
            self.assertEqual(r["chips"], {"train": 9, "val": 4, "test": 4})
            self.assertEqual(len(r["epochs"]), 25)
            self.assertEqual(job.progress()["fraction"], 1.0)
            self.assertGreater(r["test"]["claro"]["iou"], 0.8)
            info = florast.model_info(model)
            self.assertEqual((info["bands"], info["tile"], info["pixel_size"]), (1, 32, 1.0))
            out = os.path.join(d, "clases.tif")
            florast.segment(images[2][0], model, out, engine=engine).result()
            self.assertTrue(os.path.exists(out))
            # Ajuste fino: parte de lo aprendido, no de cero.
            again = florast.train_segmenter(images, os.path.join(d, "m2.safetensors"),
                                            init=model, epochs=1, **opts).result()
            self.assertLess(again["epochs"][0]["train_loss"], r["epochs"][0]["train_loss"])
            # El modelo de partida debe tener la misma forma.
            with self.assertRaises(florast.InvalidInputError):
                florast.train_segmenter(images, model, init=model, epochs=1,
                                        **{**opts, "base": 8}).result()
            print(f"\n  entrenar y segmentar: IoU de prueba {r['test']['claro']['iou']:.3f}")

    def test_classifier_then_segment(self):
        """Random Forest de punta a punta: entrenar, medir, describir y aplicar."""
        with tempfile.TemporaryDirectory() as d:
            engine = florast.Engine(memory_mib=256)
            images = [(*self._field(d, s, i, 3), s) for i, s in enumerate(["train", "val", "test"])]
            model = os.path.join(d, "rf.safetensors")
            opts = dict(class_property="tipo", trees=20, engine=engine)
            job = florast.train_classifier(images, model, unlabeled="background",
                                           indices=["exg", (2, 1)], texture_radius=[1], **opts)
            r = job.result()
            self.assertTrue(job.done)
            self.assertEqual(job.progress()["fraction"], 1.0)
            self.assertEqual(r["classes"], ["fondo", "claro"])
            self.assertEqual((r["warnings"], r["block"]), ([], None))
            self.assertGreater(r["val"]["claro"]["iou"], 0.9)
            self.assertGreater(r["test"]["claro"]["iou"], 0.9)
            self.assertEqual(sum(c["pixels"] for c in r["test"].values()), 64 * 64)
            self.assertAlmostEqual(sum(r["importance"].values()), 1.0, places=6)
            info = florast.model_info(model)
            self.assertEqual((info["arch"], info["bands"]), ("random_forest", 3))
            self.assertEqual(info["features"][:5], ["b1", "b2", "b3", "exg", "(b2-b1)/(b2+b1)"])
            self.assertEqual(info["params"]["trees"], 20)
            out = os.path.join(d, "clases.tif")
            job = florast.segment(images[2][0], model, out, engine=engine)
            job.result()
            self.assertEqual(job.report()["arch"], "random_forest")
            self.assertTrue(os.path.exists(out))
            with self.assertRaises(florast.InvalidInputError):
                florast.segment(images[2][0], model, out, tile=64, engine=engine).result()
            # Con una sola clase y sin fondo no hay nada que distinguir.
            with self.assertRaises(florast.InvalidInputError):
                florast.train_classifier(images, model, **opts).result()
            for bad in [dict(model="svn"), dict(unlabeled="x"), dict(indices=["ndvi"]),
                        dict(indices=[(0, 1)]), dict(c=1.0), dict(model="svm", trees=5),
                        dict(model="svm", kernel="poly"),
                        dict(model="svm", kernel="linear", gamma=0.1)]:
                with self.assertRaises(ValueError):
                    florast.train_classifier(images, model, **bad)

    def test_svm_then_segment(self):
        with tempfile.TemporaryDirectory() as d:
            engine = florast.Engine(memory_mib=256)
            images = [(*self._field(d, s, i), s) for i, s in enumerate(["train", "val", "test"])]
            for kernel in ("rbf", "linear"):
                model = os.path.join(d, kernel + ".safetensors")
                r = florast.train_classifier(images, model, model="svm", kernel=kernel,
                                             class_property="tipo", unlabeled="background",
                                             samples_per_class=300, engine=engine).result()
                self.assertGreater(r["test"]["claro"]["iou"], 0.9)
                self.assertEqual((r["warnings"], r["importance"]), ([], {}))
                info = florast.model_info(model)
                self.assertEqual((info["arch"], info["params"]["kernel"]), ("svm", kernel))
                self.assertEqual(info["params"]["c"], 1.0)
                out = os.path.join(d, kernel + ".tif")
                florast.segment(images[2][0], model, out, probabilities=True,
                                engine=engine).result()
                self.assertTrue(os.path.exists(out))

    def test_classifier_cancel(self):
        with tempfile.TemporaryDirectory() as d:
            engine = florast.Engine(memory_mib=256)
            image = (*self._field(d, "a", 0), "train")
            model = os.path.join(d, "rf.safetensors")
            job = florast.train_classifier([image], model, unlabeled="background",
                                           trees=1000000, engine=engine)
            while job.progress()["stage"] != "entrenamiento" and not job.done:
                time.sleep(0.01)
            t = time.perf_counter()
            job.cancel()
            self.assertTrue(job.wait(10))
            self.assertLess(time.perf_counter() - t, 1.0)
            with self.assertRaises(florast.CancelledError):
                job.result()
            self.assertFalse(os.path.exists(model))

    def test_train_rejects_bad_input(self):
        with tempfile.TemporaryDirectory() as d:
            a, b = self._field(d, "a", 0), self._field(d, "b", 1)
            out = os.path.join(d, "m.safetensors")
            with self.assertRaises(ValueError):
                florast.train_segmenter([(*a, "otra")], out)
            # División en unas imágenes y en otras no.
            with self.assertRaises(florast.InvalidInputError):
                florast.train_segmenter([(*a, "train"), b], out).result()
            # Carpeta de salida inexistente: se avisa antes de entrenar.
            with self.assertRaises(florast.InvalidInputError):
                florast.train_segmenter([a], os.path.join(d, "no", "m.safetensors")).result()
            # No cabe en memoria: error claro, sin caída.
            engine = florast.Engine(memory_mib=64)
            with self.assertRaises(florast.OutOfMemoryError):
                florast.train_segmenter([(*a, "train")], out, chip=64, batch=64,
                                        base=32, engine=engine).result()
            self.assertFalse(os.path.exists(out))

    def test_train_detector(self):
        """Ajusta una RetinaNet (pesos aleatorios de la referencia de la CI) y
        detecta con ella. Sin la referencia se omite."""
        init = os.path.join(os.environ.get("FLORAST_ML_REF", ""), "retinanet.safetensors")
        if not os.path.exists(init):
            self.skipTest("falta la referencia de PyTorch (FLORAST_ML_REF)")
        with tempfile.TemporaryDirectory() as d:
            engine = florast.Engine(memory_mib=3072)
            images = [(*self._field(d, s, i, bands=3), s)
                      for i, s in enumerate(["train", "val", "test"])]
            model = os.path.join(d, "d.safetensors")
            opts = dict(class_property="tipo", chip=64, min_size=256, engine=engine)
            t = time.perf_counter()
            job = florast.train_detector(images, model, init, epochs=12, lr=1e-3, **opts)
            r = job.result()
            t = time.perf_counter() - t
            self.assertEqual(r["classes"], ["claro"])
            self.assertEqual(r["chips"], {"train": 1, "val": 1, "test": 1})
            self.assertEqual([e["epoch"] for e in r["epochs"]], list(range(13)))
            self.assertLess(r["epochs"][-1]["train_loss"], r["epochs"][1]["train_loss"])
            self.assertEqual(r["test"]["objects"], r["test_before"]["objects"])
            self.assertEqual(florast.model_info(model)["classes"], ["claro"])
            out = os.path.join(d, "o.geojson")
            boxes = florast.detect_objects(images[2][0], model, out, score_thresh=0.0,
                                           engine=engine).result()
            with open(out, encoding="utf-8") as f:
                feats = json.load(f)["features"]
            self.assertEqual(len(feats), len(boxes))
            self.assertTrue(all(f["properties"]["class"] == "claro" for f in feats))
            print(f"\n  detector: 12 épocas en {t:.0f} s; pérdida {r['epochs'][1]['train_loss']:.3f}"
                  f" -> {r['epochs'][-1]['train_loss']:.3f}; prueba {r['test_before']} -> {r['test']}")
            # Un modelo de segmentación no sirve de detector.
            seg = os.path.join(d, "s.safetensors")
            florast.train_segmenter(images, seg, epochs=1, chip=32, base=4, depth=1,
                                    engine=engine).result()
            with self.assertRaises(florast.InvalidInputError):
                florast.detect_objects(images[2][0], seg, engine=engine).result()

    def test_train_cancel(self):
        with tempfile.TemporaryDirectory() as d:
            engine = florast.Engine(memory_mib=512)
            job = florast.train_segmenter([(*self._field(d, "a", 0), "train")],
                                          os.path.join(d, "m.safetensors"), chip=32, base=4,
                                          depth=1, epochs=100000, engine=engine)
            while not job.progress()["epochs"] and not job.done:
                time.sleep(0.02)
            t = time.perf_counter()
            job.cancel()
            self.assertTrue(job.wait(10))
            self.assertLess(time.perf_counter() - t, 1.0)
            with self.assertRaises(florast.CancelledError):
                job.result()
            # Lo último guardado sigue sirviendo.
            self.assertEqual(florast.model_info(os.path.join(d, "m.safetensors"))["tile"], 32)


class Cancellation(unittest.TestCase):
    def test_cancel_at_random_times(self):
        """Cancela en instantes al azar (búsqueda, apertura, bloques): la
        latencia debe ser < 1 s, no debe quedar memoria reservada ni salida."""
        import random

        rng = random.Random(7)
        engine = florast.Engine(memory_mib=256)
        tmp = tempfile.mkdtemp()
        worst = 0.0
        stages = set()
        for i in range(12):
            out = os.path.join(tmp, f"c{i}.tif")
            job = florast.composite(SMALL, SUMMER, out, engine=engine)
            if i % 2:
                # La mitad, durante el cálculo de bloques (lecturas de red y
                # kernels en curso).
                while job.progress()["stage"] != "procesando bloques" and not job.done:
                    time.sleep(0.05)
                time.sleep(rng.uniform(0.0, 5.0))
            else:
                time.sleep(rng.uniform(0.0, 8.0))
            stages.add(job.progress()["stage"])
            t = time.perf_counter()
            job.cancel()
            finished = job.wait(5.0)
            lat = time.perf_counter() - t
            worst = max(worst, lat)
            self.assertTrue(finished)
            try:
                job.result()
            except florast.CancelledError:
                pass  # lo esperado
            self.assertFalse(os.path.exists(out), "quedó una salida parcial")
            self.assertEqual(os.listdir(tmp), [], "quedaron temporales")
            # Lo único reservado tras cancelar es la caché de teselas.
            self.assertEqual(engine.memory_used, engine.cache_bytes, "quedó memoria reservada")
            engine.clear_cache()
            self.assertEqual(engine.memory_used, 0, "quedó memoria reservada")
        print(f"\n  cancelación: peor latencia {worst * 1000:.0f} ms; etapas {sorted(stages)}")
        self.assertLess(worst, 1.0)


class Gil(unittest.TestCase):
    def test_gil_released_during_work(self):
        """Prueba 5: mientras el motor trabaja, otro hilo de Python corre sin
        demoras apreciables (también mientras el principal espera en
        `wait`)."""
        engine = florast.Engine(memory_mib=256)
        tmp = tempfile.mkdtemp()
        calls = []
        tick = Ticker()
        tick.start()
        job = florast.composite(
            SMALL,
            SUMMER,
            os.path.join(tmp, "g.tif"),
            engine=engine,
            on_progress=lambda p: calls.append(p["stage"]),
        )
        t0 = time.perf_counter()
        # 25 s de trabajo real: búsqueda, apertura de ~800 COG y bloques.
        while time.perf_counter() - t0 < 25 and not job.wait(0.2):
            pass
        stage = job.progress()["stage"]
        job.cancel()
        job.wait()
        tick.stop.set()
        tick.join()
        p99, worst, n = tick.summary()
        print(
            f"\n  GIL: {n} despertares en {time.perf_counter() - t0:.1f} s; "
            f"atraso p99 {p99 * 1000:.1f} ms, máx {worst * 1000:.1f} ms; "
            f"etapa alcanzada: {stage}; callbacks de progreso: {len(calls)}"
        )
        self.assertGreater(len(calls), 0)
        self.assertLess(p99, 0.020)
        self.assertLess(worst, 0.100)


if __name__ == "__main__":
    unittest.main(verbosity=2)
