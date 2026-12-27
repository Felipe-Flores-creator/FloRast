# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Exporta el encoder ResNet preentrenado en ImageNet de torchvision
(licencia BSD-3-Clause) a safetensors con prefijo `encoder.`, para
`ResUNetModel::load_weights(ruta, Some("encoder."))`.

Uso: python export_encoder.py <18|34> <salida.safetensors>
Descarga los pesos (45 MB la ResNet-18): pensado para CI, no para el PC del usuario.
"""

import sys

from safetensors.torch import save_file
from torchvision.models import ResNet18_Weights, ResNet34_Weights, resnet18, resnet34

depth, out = int(sys.argv[1]), sys.argv[2]
net, w = {18: (resnet18, ResNet18_Weights), 34: (resnet34, ResNet34_Weights)}[depth]
m = net(weights=w.IMAGENET1K_V1)
sd = {f"encoder.{k}": v.detach().float().contiguous() for k, v in m.state_dict().items()
      if not k.startswith("fc.") and not k.endswith("num_batches_tracked")}
# La normalización de ImageNet que esperan estos pesos (en escala 0..1).
meta = {"source": f"torchvision resnet{depth} IMAGENET1K_V1 (BSD-3-Clause)",
        "imagenet_mean": "0.485,0.456,0.406", "imagenet_std": "0.229,0.224,0.225"}
save_file(sd, out, metadata=meta)
print(f"encoder ResNet-{depth}: {len(sd)} tensores en {out}")
