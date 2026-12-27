# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: GPL-2.0-or-later
"""Pruebas de estabilidad dentro de QGIS (aplicación con interfaz real).

Uso (Windows): qgis\\tests\\run.ps1 <carpeta_con_florast> <capa.tif> <prueba> [opciones]

Pruebas:

- ``responsiveness`` (prueba 4): con un lienzo de mapa visible que se mueve y
  acerca cada 100 ms, clics simulados sobre un botón y un temporizador de
  10 ms que mide el atraso del bucle de eventos, ejecuta el algoritmo de
  Processing de FloRast como tarea en segundo plano (modo aislado y en
  proceso). Criterio: atraso p99 < 100 ms y ningún bloqueo > 250 ms.
- ``duration`` (prueba 10): ejecuta el algoritmo N veces seguidas en la
  misma sesión (en proceso, el caso más exigente) y mide la memoria privada
  del proceso de QGIS tras cada corrida. Criterio: sin crecimiento sostenido.
- ``cancel``: cancela desde ``feedback`` durante el cálculo; la tarea debe
  terminar en < 1 s y sin salida.
- ``kill`` (prueba 9 dentro de QGIS): en modo aislado, termina a la fuerza el
  proceso ``florast-worker`` durante el cálculo. La tarea debe fallar con un
  mensaje claro, sin archivos, y QGIS debe seguir respondiendo (y poder
  ejecutar el algoritmo otra vez).

Necesita red (Earth Search).
"""

import argparse
import ctypes
import gc
import json
import os
import sys
import tempfile
import time

QGIS = os.environ.get("FLORAST_QGIS", r"C:\Program Files\QGIS 4.4.0")
sys.path += [os.path.join(QGIS, r"apps\qgis\python"), os.path.join(QGIS, r"apps\qgis\python\plugins")]
if sys.platform == "win32":
    # Sin espera por inactividad mientras corre la prueba (solo este proceso;
    # no cambia la configuración de energía): la espera corta la red.
    ctypes.windll.kernel32.SetThreadExecutionState(0x80000000 | 0x00000001)
    # Python >= 3.8 no busca las DLL de las extensiones en PATH.
    for d in (r"bin", r"apps\qgis\bin", r"apps\qt6\bin"):
        if os.path.isdir(os.path.join(QGIS, d)):
            os.add_dll_directory(os.path.join(QGIS, d))

ap = argparse.ArgumentParser()
ap.add_argument("site")
ap.add_argument("layer")
ap.add_argument("test", choices=["responsiveness", "duration", "cancel", "kill"])
ap.add_argument("--runs", type=int, default=5)
ap.add_argument("--mode", choices=["isolated", "inprocess", "both"], default="both")
ap.add_argument("--out", default=None, help="archivo JSON con los resultados")
args = ap.parse_args()
sys.path.insert(0, args.site)
sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

from qgis.core import (  # noqa: E402
    QgsApplication,
    QgsProcessingAlgRunnerTask,
    QgsProcessingContext,
    QgsProcessingFeedback,
    QgsProject,
    QgsRasterLayer,
    QgsRectangle,
)
from qgis.gui import QgsMapCanvas  # noqa: E402
from qgis.PyQt.QtCore import QElapsedTimer, QEventLoop, QPoint, Qt, QTimer  # noqa: E402
from qgis.PyQt.QtTest import QTest  # noqa: E402
from qgis.PyQt.QtWidgets import QPushButton, QVBoxLayout, QWidget  # noqa: E402

app = QgsApplication([], True)
app.setPrefixPath(os.path.join(QGIS, r"apps\qgis"), True)
app.initQgis()
from processing.core.Processing import Processing  # noqa: E402

Processing.initialize()
from florast_qgis.plugin import FloRastPlugin  # noqa: E402

plugin = FloRastPlugin()
plugin.initProcessing()
alg = QgsApplication.processingRegistry().algorithmById("florast:composite")
assert alg is not None, "no se registró florast:composite"

MULTIZONE = "-71.70,-71.66,-34.60,-34.57 [EPSG:4326]"  # xmin,xmax,ymin,ymax
SINGLE = "-71.30,-71.27,-34.80,-34.78 [EPSG:4326]"
JANUARY = ("2026-01-01", "2026-01-31")

# --- Ventana: lienzo con una capa y un botón. -------------------------------
win = QWidget()
lay = QVBoxLayout(win)
canvas = QgsMapCanvas()
button = QPushButton("clic")
clicks = [0]
button.clicked.connect(lambda: clicks.__setitem__(0, clicks[0] + 1))
lay.addWidget(canvas)
lay.addWidget(button)
win.resize(900, 700)
win.show()
layer = QgsRasterLayer(args.layer, "capa")
assert layer.isValid(), args.layer
QgsProject.instance().addMapLayer(layer)
canvas.setDestinationCrs(layer.crs())
canvas.setLayers([layer])
canvas.setExtent(layer.extent())
canvas.refresh()
home = QgsRectangle(layer.extent())


def private_mib():
    """Memoria privada del proceso (Windows), en MiB."""

    class PMC(ctypes.Structure):
        _fields_ = [
            ("cb", ctypes.c_ulong),
            ("PageFaultCount", ctypes.c_ulong),
            ("PeakWorkingSetSize", ctypes.c_size_t),
            ("WorkingSetSize", ctypes.c_size_t),
            ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPagedPoolUsage", ctypes.c_size_t),
            ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
            ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
            ("PagefileUsage", ctypes.c_size_t),
            ("PeakPagefileUsage", ctypes.c_size_t),
            ("PrivateUsage", ctypes.c_size_t),
        ]

    k32 = ctypes.windll.kernel32
    k32.GetCurrentProcess.restype = ctypes.c_void_p
    get = ctypes.windll.psapi.GetProcessMemoryInfo
    get.argtypes = [ctypes.c_void_p, ctypes.POINTER(PMC), ctypes.c_ulong]
    get.restype = ctypes.c_int
    c = PMC()
    c.cb = ctypes.sizeof(PMC)
    if not get(k32.GetCurrentProcess(), ctypes.byref(c), c.cb):
        raise OSError("GetProcessMemoryInfo falló")
    return c.PrivateUsage / 2**20


class Probe:
    """Mide el atraso del bucle de eventos e interactúa con la interfaz."""

    def __init__(self, interact=True):
        self.lat = []
        self.clock = QElapsedTimer()
        self.beat = QTimer()
        self.beat.setTimerType(Qt.TimerType.PreciseTimer)
        self.beat.setInterval(10)
        self.beat.timeout.connect(self._tick)
        self.act = QTimer()
        self.act.setInterval(100)
        self.act.timeout.connect(self._interact)
        self.step = 0
        self.interact = interact

    def start(self):
        self.clock.start()
        self.last = self.clock.nsecsElapsed()
        self.beat.start()
        if self.interact:
            self.act.start()

    def stop(self):
        self.beat.stop()
        self.act.stop()

    def _tick(self):
        now = self.clock.nsecsElapsed()
        self.lat.append(max(0.0, (now - self.last) / 1e6 - 10.0))
        self.last = now

    def _interact(self):
        self.step += 1
        k = self.step % 6
        if k == 0:
            canvas.zoomByFactor(0.8)
        elif k == 1:
            c = canvas.center()
            canvas.setCenter(type(c)(c.x() + home.width() * 0.05, c.y()))
        elif k == 2:
            QTest.mouseClick(button, Qt.MouseButton.LeftButton)
        elif k == 3:
            QTest.mouseMove(canvas.viewport(), QPoint(100 + self.step % 300, 200))
        elif k == 4:
            canvas.zoomByFactor(1.25)
        else:
            canvas.setExtent(home)
        canvas.refresh()

    def summary(self):
        s = sorted(self.lat)
        if not s:
            return {}
        return {
            "samples": len(s),
            "p50_ms": round(s[len(s) // 2], 2),
            "p99_ms": round(s[int(0.99 * (len(s) - 1))], 2),
            "max_ms": round(s[-1], 2),
            "over_100_ms": sum(1 for v in s if v > 100),
            "over_250_ms": sum(1 for v in s if v > 250),
        }


out_messages = []


class Feedback(QgsProcessingFeedback):
    """Guarda los mensajes de error y avisos del algoritmo."""

    def __init__(self):
        super().__init__()
        self.messages = []

    def reportError(self, error, fatalError=False):  # noqa: N802, N803
        self.messages.append(f"ERROR: {error}")
        super().reportError(error, fatalError)

    def pushWarning(self, warning):  # noqa: N802
        self.messages.append(f"AVISO: {warning}")
        super().pushWarning(warning)


def kill_workers():
    """Termina a la fuerza los procesos florast-worker (solo los de esta prueba
    existen en el equipo)."""
    import subprocess

    r = subprocess.run(
        ["taskkill", "/F", "/IM", "florast-worker.exe"],
        capture_output=True,
        creationflags=subprocess.CREATE_NO_WINDOW,
    )
    return r.returncode == 0


def run_alg(params, cancel_after_stage=None, probe=None, kill_after_stage=None):
    """Ejecuta el algoritmo como tarea de QGIS; devuelve (ok, resultados,
    segundos, registro, segundos desde la cancelación hasta el final)."""
    context = QgsProcessingContext()
    feedback = Feedback()
    log = []
    feedback.progressTextChanged.connect(lambda t: log.append(t))
    task = QgsProcessingAlgRunnerTask(alg, params, context, feedback)
    loop = QEventLoop()
    out = {}

    def done(ok, results):
        out["ok"] = ok
        out["results"] = results
        out["t_end"] = time.perf_counter()
        loop.quit()

    task.executed.connect(done)
    t0 = time.perf_counter()
    if probe:
        probe.start()
    watcher = None
    if kill_after_stage:
        def check_kill():
            if log and log[-1] == kill_after_stage and "t_cancel" not in out:
                out["t_cancel"] = time.perf_counter()
                # En otro hilo: esperar a taskkill en el hilo principal
                # bloquearía la interfaz y se mediría como atraso.
                import threading

                QTimer.singleShot(
                    500,
                    lambda: threading.Thread(
                        target=lambda: out.__setitem__("killed", kill_workers()), daemon=True
                    ).start(),
                )
        watcher = QTimer()
        watcher.setInterval(50)
        watcher.timeout.connect(check_kill)
        watcher.start()
    if cancel_after_stage:
        def check():
            if log and log[-1] == cancel_after_stage and "t_cancel" not in out:
                QTimer.singleShot(500, lambda: (out.__setitem__("t_cancel", time.perf_counter()), feedback.cancel()))
        watcher = QTimer()
        watcher.setInterval(50)
        watcher.timeout.connect(check)
        watcher.start()
    QgsApplication.taskManager().addTask(task)
    loop.exec()
    if watcher:
        watcher.stop()
    if probe:
        probe.stop()
    cancel_lat = out["t_end"] - out["t_cancel"] if "t_cancel" in out else None
    for m in feedback.messages:
        print("   ", m, flush=True)
    out_messages.clear()
    out_messages.extend(feedback.messages)
    if "killed" in out:
        print("    trabajador terminado a la fuerza:", out["killed"], flush=True)
    return out.get("ok"), out.get("results"), out["t_end"] - t0, log, cancel_lat


def params(extent, out, isolated, memory=256):
    return {
        "EXTENT": extent,
        "START": JANUARY[0],
        "END": JANUARY[1],
        "INDEX": 0,
        "STATISTIC": 0,
        "MASK_CLOUDS": True,
        "MAX_CLOUD": 100.0,
        "RESOLUTION": 10.0,
        "MEMORY_MIB": memory,
        "ISOLATED": isolated,
        "SKIP_FAILED": True,
        "OUTPUT": out,
    }


report = {"qgis": QgsApplication.applicationVersion() if hasattr(QgsApplication, "applicationVersion") else "", "test": args.test}
tmp = tempfile.mkdtemp()
modes = {"both": [True, False], "isolated": [True], "inprocess": [False]}[args.mode]
failures = []

if args.test == "responsiveness":
    # Línea base: el mismo lienzo e interacción, sin trabajo.
    base = Probe()
    base.start()
    loop = QEventLoop()
    QTimer.singleShot(10_000, loop.quit)
    loop.exec()
    base.stop()
    report["baseline"] = base.summary()
    print("línea base (10 s, sin trabajo):", report["baseline"], flush=True)
    for iso in modes:
        name = "aislado" if iso else "en proceso"
        probe = Probe()
        out = os.path.join(tmp, f"resp_{'iso' if iso else 'inp'}.tif")
        ok, res, secs, log, _ = run_alg(params(MULTIZONE, out, iso), probe=probe)
        summ = probe.summary()
        summ.update(ok=ok, seconds=round(secs, 1), clicks=clicks[0], stages=log)
        report[name] = summ
        print(f"{name}: {json.dumps(summ, ensure_ascii=False)}", flush=True)
        if not ok or not os.path.exists(out):
            failures.append(f"{name}: el algoritmo falló")
        if summ["p99_ms"] >= 100 or summ["over_250_ms"] > 0:
            failures.append(f"{name}: interfaz sin respuesta ({summ})")

elif args.test == "cancel":
    for iso in modes:
        name = "aislado" if iso else "en proceso"
        out = os.path.join(tmp, f"cancel_{'iso' if iso else 'inp'}.tif")
        ok, res, secs, log, lat = run_alg(params(MULTIZONE, out, iso), cancel_after_stage="procesando bloques")
        leftovers = os.listdir(tmp)
        report[name] = {"ok": ok, "cancel_s": lat, "files": leftovers, "stages": log}
        print(f"{name}: cancelación {lat if lat is None else round(lat * 1000)} ms; archivos {leftovers}", flush=True)
        if lat is None or lat >= 1.0 or leftovers:
            failures.append(f"{name}: cancelación lenta o con restos")

elif args.test == "kill":
    out = os.path.join(tmp, "kill.tif")
    probe = Probe()
    ok, res, secs, log, _ = run_alg(params(MULTIZONE, out, True), probe=probe, kill_after_stage="procesando bloques")
    summ = probe.summary()
    msgs = list(out_messages)
    leftovers = os.listdir(tmp)
    print(f"tarea: ok={ok}; archivos {leftovers}; interfaz {summ}", flush=True)
    clear = any("terminado" in m or "terminó" in m for m in msgs)
    # QGIS sigue funcionando: el mismo algoritmo corre bien después.
    out2 = os.path.join(tmp, "after.tif")
    ok2, _, secs2, _, _ = run_alg(params(SINGLE, out2, True))
    print(f"corrida posterior: ok={ok2} en {secs2:.1f} s", flush=True)
    report["kill"] = {"ok": ok, "messages": msgs, "files": leftovers, "ui": summ, "after_ok": ok2}
    if ok or not clear:
        failures.append("la tarea no informó la muerte del trabajador con claridad")
    if leftovers:
        failures.append(f"quedaron archivos: {leftovers}")
    if summ.get("over_250_ms", 1) > 0:
        failures.append("la interfaz se bloqueó")
    if not ok2:
        failures.append("el algoritmo no volvió a funcionar después")

else:  # duration
    for iso in modes:
        name = "aislado" if iso else "en proceso"
        series = []
        for i in range(args.runs):
            out = os.path.join(tmp, f"dur_{'iso' if iso else 'inp'}_{i}.tif")
            ok, res, secs, log, _ = run_alg(params(SINGLE, out, iso))
            gc.collect()
            for _ in range(20):
                app.processEvents()
                time.sleep(0.05)
            mem = private_mib()
            series.append(round(mem, 1))
            print(f"{name} corrida {i + 1}: ok={ok} {secs:.1f} s; memoria privada de QGIS {mem:.1f} MiB", flush=True)
            if not ok:
                failures.append(f"{name}: corrida {i + 1} falló")
        report[name] = {"private_mib": series}
        # Crecimiento entre la 2.ª y la última (la 1.ª incluye inicializaciones).
        if len(series) >= 3:
            growth = series[-1] - series[1]
            report[name]["growth_mib"] = round(growth, 1)
            if growth > 20:
                failures.append(f"{name}: la memoria crece {growth:.1f} MiB entre corridas")

report["failures"] = failures
if args.out:
    with open(args.out, "w", encoding="utf-8", newline="\n") as f:
        json.dump(report, f, ensure_ascii=False, indent=2)
print("FALLAS:" if failures else "OK", failures if failures else "", flush=True)
plugin.unload()
QgsProject.instance().removeAllMapLayers()
app.exitQgis()
sys.exit(1 if failures else 0)
