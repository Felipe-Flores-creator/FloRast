# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Genera la referencia PyTorch para la prueba `crates/florast-ml/tests/torch_ref.rs`.

Uso: python make_ref.py <carpeta>
Escribe unet.safetensors (pesos + metadatos), input.bin y expected.bin
(f32 little-endian) y shapes.json. Corre en CI, no en el PC del usuario.
"""

import json
import sys
from pathlib import Path

import torch

from resunet import ResUNet, state
from unet import UNet, save_florast

out = Path(sys.argv[1])
out.mkdir(parents=True, exist_ok=True)
torch.manual_seed(0)
cfg = dict(in_channels=3, classes=3, base=8, depth=3)
m = UNet(**cfg)
# Estadísticas de BatchNorm no triviales, para que importen.
with torch.no_grad():
    for mod in m.modules():
        if isinstance(mod, torch.nn.BatchNorm2d):
            mod.running_mean.uniform_(-0.5, 0.5)
            mod.running_var.uniform_(0.5, 2.0)
            mod.weight.uniform_(0.5, 1.5)
            mod.bias.uniform_(-0.2, 0.2)
m.eval()
x = torch.randn(1, 3, 64, 96)
with torch.no_grad():
    p = m(x)
save_florast(m, out / "unet.safetensors", classes=["a", "b", "c"], mean=[0.0] * 3,
             std=[1.0] * 3, in_channels=3, base=8, depth=3)
x.numpy().astype("<f4").tofile(out / "input.bin")
p.numpy().astype("<f4").tofile(out / "expected.bin")
(out / "shapes.json").write_text(json.dumps({"input": list(x.shape), "expected": list(p.shape)}))

# U-Net con encoder ResNet-18 (pesos aleatorios: la prueba es de arquitectura).
import json as _json
from safetensors.torch import save_file

torch.manual_seed(1)
r = ResUNet(classes=2, resnet=18)
with torch.no_grad():
    for mod in r.modules():
        if isinstance(mod, torch.nn.BatchNorm2d):
            mod.running_mean.uniform_(-0.2, 0.2)
            mod.running_var.uniform_(0.5, 2.0)
            mod.weight.uniform_(0.5, 1.5)
            mod.bias.uniform_(-0.2, 0.2)
r.eval()
with torch.no_grad():
    pr = r(x)
meta = {"arch": "resunet", "version": 1, "in_channels": 3, "classes": ["a", "b"],
        "resnet": 18, "mean": [0.0] * 3, "std": [1.0] * 3}
save_file(state(r), str(out / "resunet.safetensors"), metadata={"florast": _json.dumps(meta)})
pr.numpy().astype("<f4").tofile(out / "expected_resunet.bin")

# RetinaNet ResNet-50 FPN (la de DeepForest) con pesos aleatorios: compara
# preprocesado (escala, normalización, redimensionado, relleno), red, orden
# de las salidas y anclas.
from torchvision.models.detection import retinanet_resnet50_fpn

torch.manual_seed(2)
det = retinanet_resnet50_fpn(weights=None, weights_backbone=None, num_classes=1)
with torch.no_grad():
    for mod in det.modules():
        if isinstance(mod, torch.nn.BatchNorm2d):
            mod.running_mean.uniform_(-0.2, 0.2)
            mod.running_var.uniform_(0.5, 2.0)
            mod.weight.uniform_(0.5, 1.5)
            mod.bias.uniform_(-0.2, 0.2)
det.eval()
img = (torch.rand(3, 200, 240) * 255).round()
with torch.no_grad():
    il, _ = det.transform([img / 255.0])
    feats = list(det.backbone(il.tensors).values())
    ho = det.head(feats)
    anchors = det.anchor_generator(il, feats)[0]
save_file(state(det), str(out / "retinanet.safetensors"))
img.numpy().astype("<f4").tofile(out / "det_input.bin")
ho["cls_logits"][0].numpy().astype("<f4").tofile(out / "det_logits.bin")
ho["bbox_regression"][0].numpy().astype("<f4").tofile(out / "det_regression.bin")
anchors.numpy().astype("<f4").tofile(out / "det_anchors.bin")
(out / "det_shapes.json").write_text(json.dumps({
    "input": list(img.shape), "resized": list(il.image_sizes[0]),
    "padded": list(il.tensors.shape[-2:]), "levels": [list(f.shape[-2:]) for f in feats],
    "anchors": list(anchors.shape)}))

# Pérdida de entrenamiento con cajas de tamaños variados (una diminuta, que
# solo consigue ancla por la regla de baja calidad), en píxeles rellenados.
boxes = [[40.0, 60.0, 200.0, 180.0], [300.0, 300.0, 340.0, 390.0], [500.0, 100.0, 509.0, 108.0],
         [610.0, 420.0, 900.0, 780.0]]
target = [{"boxes": torch.tensor(boxes), "labels": torch.zeros(len(boxes), dtype=torch.int64)}]
empty = [{"boxes": torch.zeros((0, 4)), "labels": torch.zeros(0, dtype=torch.int64)}]
with torch.no_grad():
    full = det.compute_loss(target, ho, [anchors])
    none = det.compute_loss(empty, ho, [anchors])
(out / "det_loss.json").write_text(json.dumps({
    "boxes": boxes, "class": full["classification"].item(), "bbox": full["bbox_regression"].item(),
    "empty_class": none["classification"].item(), "empty_bbox": none["bbox_regression"].item()}))
print("referencia escrita en", out, "torch", torch.__version__)
