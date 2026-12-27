# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Genera la referencia de scikit-learn para `crates/florast-ml/tests/sklearn_ref.rs`.

Uso: python make_sklearn_ref.py <carpeta>
Entrena un Random Forest de scikit-learn, lo guarda en el formato de FloRast y deja sus
probabilidades (f64) para compararlas, además de la exactitud con varias semillas.
De la SVM (RBF y lineal, una clase contra el resto) deja la función de decisión: el problema
tiene una sola solución, así que FloRast debe llegar a la misma.
"""

import json
import sys
from pathlib import Path

import numpy as np
import sklearn
from safetensors.numpy import save_file
from sklearn.ensemble import RandomForestClassifier
from sklearn.multiclass import OneVsRestClassifier
from sklearn.preprocessing import StandardScaler
from sklearn.svm import SVC

out = Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)
CLASSES, P = 4, 6
LEAF = np.uint32(0xFFFFFFFF)


def data(n, seed):
    """Clases que dependen de varias variables a la vez, con 5 % de etiquetas al azar."""
    rng = np.random.default_rng(seed)
    x = rng.uniform(-1, 1, (n, P)).astype("float32")
    x[:, 4] = np.round(x[:, 4] * 5)  # valores repetidos: empates al ordenar
    r = x[:, 0] ** 2 + x[:, 1] ** 2
    y = (r > 0.5).astype("uint8") + 2 * (x[:, 2] * x[:, 3] > 0.05).astype("uint8")
    y = np.where(rng.random(n) < 0.05, rng.integers(0, CLASSES, n), y).astype("uint8")
    return x, y


def export(forest, path):
    cols = {k: [] for k in ("roots", "feature", "threshold", "left", "right", "probs")}
    nodes = leaves = 0
    for est in forest.estimators_:
        t = est.tree_
        leaf = t.children_left < 0
        # Umbral f64 -> f32 hacia abajo: con variables f32 la comparación no cambia.
        thr = t.threshold.astype("float32")
        thr = np.where(thr.astype("float64") > t.threshold, np.nextafter(thr, np.float32(-np.inf)), thr)
        row = np.cumsum(leaf) - 1 + leaves
        v = t.value[:, 0, :]
        cols["roots"].append([nodes])
        cols["feature"].append(np.where(leaf, LEAF, t.feature.astype("int64")))
        cols["threshold"].append(np.where(leaf, 0, thr))
        cols["left"].append(np.where(leaf, row, t.children_left + nodes))
        cols["right"].append(np.where(leaf, 0, t.children_right + nodes))
        cols["probs"].append((v / v.sum(1, keepdims=True))[leaf])
        nodes += len(leaf)
        leaves += int(leaf.sum())
    kind = {"threshold": "float32", "probs": "float32"}
    tensors = {k: np.ascontiguousarray(np.concatenate(v).astype(kind.get(k, "uint32"))) for k, v in cols.items()}
    meta = {"arch": "random_forest", "version": 1, "in_channels": P,
            "classes": [f"c{k}" for k in range(CLASSES)], "mean": [0.0] * P, "std": [1.0] * P,
            "classic": {"features": {"bands": P, "list": [{"kind": "band", "band": b} for b in range(P)]}}}
    save_file(tensors, str(path), metadata={"florast": json.dumps(meta)})


x, y = data(4000, 0)
xt, yt = data(4000, 1)
scores = []
for seed in range(5):
    f = RandomForestClassifier(100, random_state=seed, n_jobs=-1).fit(x, y)
    scores.append(float((f.predict(xt) == yt).mean()))
# Hojas de varios píxeles: proporciones que no son solo 0 o 1.
f = RandomForestClassifier(100, min_samples_leaf=7, random_state=0, n_jobs=-1).fit(x, y)
export(f, out / "forest.safetensors")
f.predict_proba(xt).astype("<f8").tofile(out / "forest_proba.bin")
SVM_N = 1500
scaler = StandardScaler().fit(x[:SVM_N].astype("float64"))
z, zt = (scaler.transform(v.astype("float64")) for v in (x[:SVM_N], xt))
# Para la lineal, clases que sí se separan con planos (las otras quedarían todas empatadas).
rng = np.random.default_rng(2)
yl = np.where(rng.random(len(x)) < 0.05, rng.integers(0, CLASSES, len(x)), x[:, :CLASSES].argmax(1))
yl = yl.astype("uint8")
for kernel, target in (("rbf", y), ("linear", yl)):
    svc = SVC(kernel=kernel, C=2.0, gamma=1 / P, tol=1e-4, max_iter=1_000_000)
    m = OneVsRestClassifier(svc).fit(z, target[:SVM_N])
    m.decision_function(zt).astype("<f8").tofile(out / f"svm_{kernel}.bin")
    print("SVM", kernel, "exactitud en su muestra", float(m.score(z, target[:SVM_N])))
for name, a, kind in [("x", x, "<f4"), ("y", y, "u1"), ("yl", yl, "u1"), ("xt", xt, "<f4"), ("yt", yt, "u1")]:
    a.astype(kind).tofile(out / f"{name}.bin")
(out / "sklearn.json").write_text(json.dumps(
    {"features": P, "classes": CLASSES, "accuracy": scores, "svm_samples": SVM_N, "version": sklearn.__version__}))
print("scikit-learn", sklearn.__version__, "exactitud", scores)
