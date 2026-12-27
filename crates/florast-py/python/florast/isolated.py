# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Modo aislado: el motor corre en otro proceso (``florast-worker``).

Si el trabajador muere por cualquier motivo (fallo nativo, falta de memoria
del sistema, terminación forzada), el proceso que llama —por ejemplo
QGIS— sigue vivo y recibe un :class:`WorkerError` con el código de salida y
el final de stderr.

La interfaz es la de :class:`florast.Job`: ``progress()``, ``cancel()``,
``wait(timeout)``, ``done`` y ``result()``. El trabajador se lanza con una
ruta explícita (nunca ``sys.executable`` ni ``multiprocessing``, que dentro
de QGIS abren otra instancia de QGIS).

Protocolo: JSON por líneas sobre stdin/stdout (ver
``crates/florast-worker/src/main.rs``).
"""

import json
import os
import subprocess
import sys
import threading
import time
from collections import deque

from ._florast import (
    CancelledError,
    CorruptFileError,
    FileError,
    FloRastError,
    InternalError,
    InvalidInputError,
    NetworkError,
    NotFoundError,
    OutOfMemoryError,
    UnsupportedError,
)

#: Espera tras pedir la cancelación antes de terminar el proceso a la fuerza.
CANCEL_GRACE = 1.0

_KINDS = {
    "Cancelled": CancelledError,
    "InvalidInput": InvalidInputError,
    "Unsupported": UnsupportedError,
    "Network": NetworkError,
    "NotFound": NotFoundError,
    "CorruptFile": CorruptFileError,
    "File": FileError,
    "OutOfMemory": OutOfMemoryError,
    "Internal": InternalError,
}


class WorkerError(FloRastError):
    """El proceso trabajador terminó sin entregar un resultado (murió o fue
    terminado). Atributos: ``exit_code`` y ``stderr`` (final de su salida
    de error)."""

    def __init__(self, message, exit_code=None, stderr=""):
        super().__init__(message)
        self.exit_code = exit_code
        self.stderr = stderr


def worker_path():
    """Ruta del ejecutable ``florast-worker``: la variable de entorno
    ``FLORAST_WORKER`` o el que viene dentro del paquete."""
    env = os.environ.get("FLORAST_WORKER")
    if env:
        return env
    exe = "florast-worker.exe" if sys.platform == "win32" else "florast-worker"
    return os.path.join(os.path.dirname(os.path.abspath(__file__)), "bin", exe)


class IsolatedJob:
    """Trabajo que corre en un proceso trabajador."""

    def __init__(self, request, worker=None):
        path = worker or worker_path()
        if not os.path.isfile(path):
            raise FileError(
                f"no se encontró el trabajador de FloRast en '{path}'; "
                "reinstale florast o defina FLORAST_WORKER"
            )
        flags = 0
        if sys.platform == "win32":
            flags = subprocess.CREATE_NO_WINDOW  # sin ventana de consola
        t0 = time.perf_counter()
        self._proc = subprocess.Popen(
            [path],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            creationflags=flags,
            text=True,
            encoding="utf-8",
            errors="replace",
            bufsize=1,
        )
        self.spawn_seconds = time.perf_counter() - t0
        self._lock = threading.Lock()
        self._done = threading.Event()
        self._progress = {
            "stage": "en cola",
            "fraction": 0.0,
            "blocks_done": 0,
            "blocks_total": 0,
            "elapsed": 0.0,
            "eta": None,
        }
        self._final = None  # mensaje "result" o "error"
        self._warnings = []
        self._stderr = deque(maxlen=50)
        self._cancel_requested = False
        self._killed = False
        self.pid = self._proc.pid
        self._output = (request.get("params") or {}).get("output")
        self._send(request)
        self._out = threading.Thread(target=self._read_stdout, name="florast-worker-out", daemon=True)
        self._err = threading.Thread(target=self._read_stderr, name="florast-worker-err", daemon=True)
        self._out.start()
        self._err.start()

    def _send(self, msg):
        try:
            self._proc.stdin.write(json.dumps(msg) + "\n")
            self._proc.stdin.flush()
        except (OSError, ValueError):
            pass  # el trabajador ya terminó: lo informa _read_stdout

    def _read_stdout(self):
        for line in self._proc.stdout:
            try:
                msg = json.loads(line)
            except ValueError:
                continue
            t = msg.get("type")
            with self._lock:
                if t == "progress":
                    self._progress = {k: v for k, v in msg.items() if k != "type"}
                elif t == "log":
                    self._warnings.append(msg.get("message", ""))
                elif t in ("result", "error"):
                    self._final = msg
        self._proc.wait()
        self._err.join(timeout=1.0)
        for pipe in (self._proc.stdin, self._proc.stdout, self._proc.stderr):
            try:
                pipe.close()
            except (OSError, ValueError):
                pass
        with self._lock:
            ok = bool(self._final and self._final.get("type") == "result")
        if not ok:
            self._remove_partial()
        self._done.set()

    def _remove_partial(self):
        # Un trabajador terminado a la fuerza no alcanza a borrar su archivo
        # temporal. Su nombre lleva el pid del trabajador, así que se borra
        # solo ese (nunca la salida final ni temporales de otros procesos).
        if not self._output:
            return
        folder = os.path.dirname(os.path.abspath(self._output)) or "."
        prefix = f".{os.path.basename(self._output)}.florast-tmp-{self.pid}-"
        try:
            names = os.listdir(folder)
        except OSError:
            return
        for name in names:
            if name.startswith(prefix):
                try:
                    os.remove(os.path.join(folder, name))
                except OSError:
                    pass

    def _read_stderr(self):
        for line in self._proc.stderr:
            self._stderr.append(line.rstrip("\n"))

    def progress(self):
        """Último progreso conocido (no bloquea)."""
        with self._lock:
            return dict(self._progress)

    def warnings(self):
        """Avisos recibidos (escenas omitidas, etc.)."""
        with self._lock:
            return list(self._warnings)

    @property
    def done(self):
        return self._done.is_set()

    def cancel(self):
        """Pide la cancelación (no bloquea). Si el trabajador no termina en
        ``CANCEL_GRACE`` segundos, se lo termina a la fuerza."""
        if self._cancel_requested or self.done:
            return
        self._cancel_requested = True
        self._send({"op": "cancel"})
        threading.Thread(target=self._enforce_cancel, name="florast-worker-cancel", daemon=True).start()

    def _enforce_cancel(self):
        if not self._done.wait(CANCEL_GRACE):
            self.kill()

    def kill(self):
        """Termina el proceso trabajador a la fuerza."""
        self._killed = True
        try:
            self._proc.kill()
        except OSError:
            pass

    def wait(self, timeout=None):
        """Espera como máximo ``timeout`` s; ``True`` si terminó."""
        return self._done.wait(timeout)

    def result(self):
        """Espera el final y devuelve el dict del resultado, o lanza la
        excepción del error (``WorkerError`` si el proceso murió)."""
        self._done.wait()
        with self._lock:
            final = self._final
        code = self._proc.returncode
        if final and final.get("type") == "result":
            return {k: v for k, v in final.items() if k != "type"}
        if final and final.get("type") == "error":
            raise _KINDS.get(final.get("kind"), FloRastError)(final.get("message", ""))
        if self._cancel_requested:
            raise CancelledError("operación cancelada (el trabajador se terminó a la fuerza)")
        tail = "\n".join(self._stderr)
        how = "fue terminado" if self._killed else "terminó inesperadamente"
        raise WorkerError(
            f"el proceso trabajador de FloRast {how} (código de salida {code}) "
            f"sin entregar un resultado. El proceso principal sigue funcionando."
            + (f"\nÚltimas líneas de su salida de error:\n{tail}" if tail else ""),
            exit_code=code,
            stderr=tail,
        )

    def __del__(self):
        # Soltar el trabajo sin esperar lo cancela (como `florast.Job`).
        try:
            if not self.done:
                self.kill()
        except Exception:
            pass


def composite(bbox=None, datetime=None, output=None, *, memory_mib=None, threads=None, worker=None, **params):
    """Como :func:`florast.composite`, pero en un proceso trabajador.
    ``memory_mib``/``threads`` configuran el motor del trabajador."""
    params = dict(
        params,
        bbox=list(bbox) if bbox is not None else None,
        datetime=datetime,
        output=os.fspath(output) if output is not None else None,
    )
    if params.get("aoi") is not None:
        params["aoi"] = os.fspath(params["aoi"])
    if "scl_exclude" in params and params["scl_exclude"] is not None:
        params["scl_exclude"] = list(params["scl_exclude"])
    request = {
        "op": "composite",
        "params": params,
        "engine": {"memory_mib": memory_mib, "threads": threads},
    }
    return IsolatedJob(request, worker=worker)


def zonal_stats(raster, zones, output, *, memory_mib=None, threads=None, worker=None, **params):
    """Como :func:`florast.zonal_stats`, pero en un proceso trabajador."""
    params = dict(
        params,
        raster=os.fspath(raster),
        zones=os.fspath(zones),
        output=os.fspath(output),
    )
    request = {
        "op": "zonal",
        "params": params,
        "engine": {"memory_mib": memory_mib, "threads": threads},
    }
    return IsolatedJob(request, worker=worker)
