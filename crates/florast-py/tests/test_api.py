"""Pruebas de los bindings de Python (sin dependencias fuera de la stdlib).

Uso: python -I -X utf8 tests/test_api.py [carpeta_con_florast]

Si se da la carpeta, se agrega a sys.path (permite probar una wheel
instalada con ``pip install --target`` sin tocar el Python de QGIS).
Necesita red (Earth Search) para las pruebas de cancelación y de GIL.
"""

import os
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
        det = florast.detect_trees("x.tif", "no_existe.safetensors")
        self.assertTrue(det.wait(30))
        self.assertTrue(det.done())
        self.assertEqual(set(det.progress()), {"done", "total"})
        with self.assertRaises(florast.FileError):
            det.result()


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
