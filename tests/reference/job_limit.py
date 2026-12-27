# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Prueba de límite estricto de memoria en Windows (equivalente de la prueba de
cgroup): ejecuta `memtest` dentro de un Job Object con límite de memoria por
proceso (JOB_OBJECT_LIMIT_PROCESS_MEMORY, memoria comprometida) y comprueba
que termina bien. Si el proceso superara el límite, sus reservas fallarían y
el proceso abortaría: la prueba falla.

Uso (cualquier Python 3 de Windows; no necesita GDAL):
    python job_limit.py <memtest.exe> <dir> <tamaño> <tesela_origen> <tesela_salida> <presupuesto_MiB> <límite_MiB>

Primero corre sin límite (pero dentro de un job) para informar el pico de
memoria comprometida; luego con el límite. Sale con 0 si la corrida con
límite termina con éxito.
"""
import ctypes
import os
import subprocess
import sys
from ctypes import wintypes as wt

k32 = ctypes.WinDLL("kernel32", use_last_error=True)

JobObjectExtendedLimitInformation = 9
JOB_OBJECT_LIMIT_PROCESS_MEMORY = 0x100
JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE = 0x2000


class IO_COUNTERS(ctypes.Structure):
    _fields_ = [(n, ctypes.c_ulonglong) for n in (
        "ReadOperationCount", "WriteOperationCount", "OtherOperationCount",
        "ReadTransferCount", "WriteTransferCount", "OtherTransferCount")]


class BASIC(ctypes.Structure):
    _fields_ = [
        ("PerProcessUserTimeLimit", ctypes.c_longlong),
        ("PerJobUserTimeLimit", ctypes.c_longlong),
        ("LimitFlags", wt.DWORD),
        ("MinimumWorkingSetSize", ctypes.c_size_t),
        ("MaximumWorkingSetSize", ctypes.c_size_t),
        ("ActiveProcessLimit", wt.DWORD),
        ("Affinity", ctypes.c_size_t),
        ("PriorityClass", wt.DWORD),
        ("SchedulingClass", wt.DWORD),
    ]


class EXTENDED(ctypes.Structure):
    _fields_ = [
        ("BasicLimitInformation", BASIC),
        ("IoInfo", IO_COUNTERS),
        ("ProcessMemoryLimit", ctypes.c_size_t),
        ("JobMemoryLimit", ctypes.c_size_t),
        ("PeakProcessMemoryUsed", ctypes.c_size_t),
        ("PeakJobMemoryUsed", ctypes.c_size_t),
    ]


k32.CreateJobObjectW.restype = wt.HANDLE
k32.CreateJobObjectW.argtypes = [ctypes.c_void_p, wt.LPCWSTR]
k32.SetInformationJobObject.argtypes = [wt.HANDLE, ctypes.c_int, ctypes.c_void_p, wt.DWORD]
k32.QueryInformationJobObject.argtypes = [wt.HANDLE, ctypes.c_int, ctypes.c_void_p, wt.DWORD, ctypes.c_void_p]
k32.AssignProcessToJobObject.argtypes = [wt.HANDLE, wt.HANDLE]
k32.CloseHandle.argtypes = [wt.HANDLE]

MIB = 1024 * 1024


def run(cmd, limit_mib):
    job = k32.CreateJobObjectW(None, None)
    if not job:
        raise OSError(ctypes.get_last_error(), "CreateJobObject")
    info = EXTENDED()
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    if limit_mib:
        info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY
        info.ProcessMemoryLimit = limit_mib * MIB
    if not k32.SetInformationJobObject(job, JobObjectExtendedLimitInformation, ctypes.byref(info), ctypes.sizeof(info)):
        raise OSError(ctypes.get_last_error(), "SetInformationJobObject")
    env = dict(os.environ, FLORAST_MEMTEST_WAIT="1")
    p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env)
    # Espera a que los datos de entrada estén generados (fuera de la medición).
    line = p.stdout.readline().strip()
    if line != "listo_para_medir":
        out, err = p.communicate()
        raise RuntimeError(f"memtest no arrancó: {line} {out} {err}")
    if not k32.AssignProcessToJobObject(job, wt.HANDLE(int(p._handle))):
        raise OSError(ctypes.get_last_error(), "AssignProcessToJobObject")
    out, err = p.communicate("\n")
    q = EXTENDED()
    k32.QueryInformationJobObject(job, JobObjectExtendedLimitInformation, ctypes.byref(q), ctypes.sizeof(q), None)
    k32.CloseHandle(job)
    return p.returncode, out, err, q.PeakProcessMemoryUsed / MIB


def main():
    exe, d, size, st, ot, budget, limit = sys.argv[1:8]
    cmd = [exe, d, size, st, ot, budget]
    ok = True
    for lim in (0, int(limit)):
        code, out, err, peak = run(cmd, lim)
        metrics = dict(l.split("=", 1) for l in out.split() if "=" in l)
        label = f"límite {lim} MiB" if lim else "sin límite"
        print(f"[{label}] código={code} pico_comprometido={peak:.1f} MiB presupuesto={budget} MiB "
              f"datos/presupuesto={metrics.get('data_over_budget_x')}× heap_pico={metrics.get('heap_peak_mib')} MiB "
              f"t={metrics.get('elapsed_s')} s")
        if code != 0:
            print("stderr:", err.strip()[-500:])
            ok = False
    print("RESULTADO:", "PASA" if ok else "FALLA")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
