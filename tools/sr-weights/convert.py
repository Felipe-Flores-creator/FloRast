# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Convierte los pesos publicados de SEN2SRLite al formato de FloRast.

Fuente: https://huggingface.co/tacofoundation/SEN2SR (licencia CC0-1.0),
archivos SEN2SRLite/NonReference_RGBN_x4/model.safetensor y
SEN2SRLite/Reference_RSWIR_x2/model.safetensor.

Cada convolución de entrenamiento (1x1 -> 3x3 -> 1x1 más un atajo 1x1) es
lineal: se reduce a una sola convolución 3x3 equivalente. En los pesos
publicados todos los bloques reciben la misma entrada y la salida usa solo el
primero y el último: los intermedios no influyen y no se guardan.

Uso: python -I convert.py entrada.safetensor salida.safetensors
Necesita numpy y safetensors. Solo lee datos: no ejecuta código del modelo.
"""

import sys

import numpy as np
from safetensors.numpy import load_file, save_file


def fuse(w, name):
    g = lambda k: w[f"{name}.{k}"].astype(np.float64)  # noqa: E731
    w1, b1 = g("conv.0.weight")[:, :, 0, 0], g("conv.0.bias")
    w2, b2 = g("conv.1.weight"), g("conv.1.bias")
    w3, b3 = g("conv.2.weight")[:, :, 0, 0], g("conv.2.bias")
    weight = np.einsum("oq,qpab,pi->oiab", w3, w2, w1, optimize=True)
    weight[:, :, 1, 1] += g("sk.weight")[:, :, 0, 0]
    bias = w3 @ (w2.sum((2, 3)) @ b1 + b2) + b3 + g("sk.bias")
    return weight, bias


def main(src, dst):
    w = load_file(src)
    last = max(int(k.split(".")[1]) for k in w if k.startswith("blocks."))
    out = {}

    def put(name, weight, bias):
        out[f"{name}.weight"] = np.ascontiguousarray(weight, dtype=np.float32)
        out[f"{name}.bias"] = np.ascontiguousarray(bias, dtype=np.float32)

    put("conv_1", *fuse(w, "conv_1"))
    for new, old in (("first", 0), ("last", last)):
        for c in ("c1", "c2", "c3"):
            put(f"{new}.{c}", *fuse(w, f"blocks.{old}.{c}_r"))
    put("conv_2", *fuse(w, "conv_2"))
    put("conv_cat", w["conv_cat.weight"], w["conv_cat.bias"])
    put("up", w["upsampler.0.weight"], w["upsampler.0.bias"])
    save_file(
        out,
        dst,
        {
            "source": "https://huggingface.co/tacofoundation/SEN2SR (SEN2SRLite)",
            "license": "CC0-1.0",
        },
    )
    print(dst, sum(a.size for a in out.values()), "parámetros")


if __name__ == "__main__":
    main(*sys.argv[1:3])
