"""Genera la referencia PyTorch para la prueba `crates/florast-ml/tests/torch_ref.rs`.

Uso: python make_ref.py <carpeta>
Escribe unet.safetensors (pesos + metadatos), input.bin y expected.bin
(f32 little-endian) y shapes.json. Corre en CI, no en el PC del usuario.
"""

import json
import sys
from pathlib import Path

import torch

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
print("referencia escrita en", out, "torch", torch.__version__)
