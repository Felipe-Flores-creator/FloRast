# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Pruebas del modo aislado (proceso trabajador `florast-worker`).

Uso: python -I -X utf8 tests/test_isolated.py [carpeta_con_florast]

Prueba 9: matar el trabajador a la fuerza (y que muera solo por un fallo
nativo) deja vivo al proceso que llama, con un error claro y sin archivos
temporales. Necesita red (Earth Search) para las pruebas con trabajo real.
"""

import os
import sys
import tempfile
import time
import unittest

if len(sys.argv) > 1 and os.path.isdir(sys.argv[1]):
    sys.path.insert(0, sys.argv.pop(1))

import florast  # noqa: E402
from florast import isolated  # noqa: E402

SUMMER = "2025-12-01T00:00:00Z/2026-02-28T23:59:59Z"
SMALL = (-72.04, -34.42, -71.98, -34.38)


def wait_stage(job, stage, limit=60):
    t = time.perf_counter()
    while job.progress()["stage"] != stage and not job.done:
        if time.perf_counter() - t > limit:
            raise AssertionError(f"no llegó a la etapa {stage!r}")
        time.sleep(0.05)


class Isolated(unittest.TestCase):
    def test_worker_is_bundled(self):
        self.assertTrue(os.path.isfile(isolated.worker_path()), isolated.worker_path())

    def test_invalid_request(self):
        job = isolated.composite((10, 0, 5, 1), SUMMER, "x.tif")
        with self.assertRaises(florast.InvalidInputError):
            job.result()
        job = isolated.composite(SMALL, SUMMER, "x.tif", index="foo")
        with self.assertRaises(florast.InvalidInputError):
            job.result()
        self.assertEqual(job._proc.returncode, 3)

    def test_native_crash_does_not_take_down_the_caller(self):
        job = isolated.IsolatedJob({"op": "_abort"})
        with self.assertRaises(isolated.WorkerError) as cm:
            job.result()
        self.assertNotEqual(cm.exception.exit_code, 0)
        self.assertIn("sigue funcionando", str(cm.exception))
        print(f"\n  fallo nativo: código {cm.exception.exit_code}; arranque {job.spawn_seconds * 1000:.1f} ms")

    def test_kill_during_work(self):
        """Prueba 9: terminación forzada mientras procesa bloques."""
        tmp = tempfile.mkdtemp()
        out = os.path.join(tmp, "k.tif")
        job = isolated.composite(SMALL, SUMMER, out, memory_mib=256)
        wait_stage(job, "procesando bloques")
        time.sleep(1.0)
        t = time.perf_counter()
        job.kill()
        self.assertTrue(job.wait(5.0))
        lat = time.perf_counter() - t
        with self.assertRaises(isolated.WorkerError) as cm:
            job.result()
        self.assertIn("terminado", str(cm.exception))
        self.assertEqual(os.listdir(tmp), [], "quedaron archivos")
        print(f"\n  terminación forzada: {lat * 1000:.0f} ms; {cm.exception}")

    def test_cancel(self):
        tmp = tempfile.mkdtemp()
        out = os.path.join(tmp, "c.tif")
        job = isolated.composite(SMALL, SUMMER, out, memory_mib=256)
        wait_stage(job, "procesando bloques")
        time.sleep(0.5)
        t = time.perf_counter()
        job.cancel()
        self.assertTrue(job.wait(5.0))
        lat = time.perf_counter() - t
        with self.assertRaises(florast.CancelledError):
            job.result()
        self.assertEqual(job._proc.returncode, 2, "debió terminar solo, no a la fuerza")
        self.assertEqual(os.listdir(tmp), [])
        print(f"\n  cancelación en modo aislado: {lat * 1000:.0f} ms")
        self.assertLess(lat, 1.0)

    def test_parent_gone_stops_worker(self):
        """Si el padre cierra stdin (p. ej. porque murió), el trabajador
        cancela y termina solo."""
        tmp = tempfile.mkdtemp()
        job = isolated.composite(SMALL, SUMMER, os.path.join(tmp, "p.tif"), memory_mib=256)
        wait_stage(job, "apertura de escenas")
        job._proc.stdin.close()
        self.assertTrue(job.wait(5.0))
        self.assertEqual(job._proc.returncode, 2)


if __name__ == "__main__":
    unittest.main(verbosity=2)
