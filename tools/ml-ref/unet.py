# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""U-Net de referencia en PyTorch, idéntica a `crates/florast-ml/src/unet.rs`.

Mismos nombres de parámetros (`enc.l`, `dec.l`, `head`) para que los pesos
de `state_dict()` se carguen directo en FloRast.
"""

import torch
from torch import nn


class DoubleConv(nn.Module):
    def __init__(self, cin: int, cout: int):
        super().__init__()
        self.conv1 = nn.Conv2d(cin, cout, 3, padding=1, bias=False)
        self.bn1 = nn.BatchNorm2d(cout)
        self.conv2 = nn.Conv2d(cout, cout, 3, padding=1, bias=False)
        self.bn2 = nn.BatchNorm2d(cout)

    def forward(self, x):
        x = torch.relu(self.bn1(self.conv1(x)))
        return torch.relu(self.bn2(self.conv2(x)))


def up2(x):
    """Ampliación ×2 exacta (repite cada píxel 2×2)."""
    return x.repeat_interleave(2, dim=2).repeat_interleave(2, dim=3)


class UNet(nn.Module):
    def __init__(self, in_channels: int, classes: int, base: int, depth: int):
        super().__init__()
        ch = [base << l for l in range(depth + 1)]
        self.depth = depth
        self.enc = nn.ModuleList(
            [DoubleConv(in_channels if l == 0 else ch[l - 1], ch[l]) for l in range(depth + 1)]
        )
        self.dec = nn.ModuleList([DoubleConv(ch[l + 1] + ch[l], ch[l]) for l in range(depth)])
        self.head = nn.Conv2d(base, classes, 1)

    def logits(self, x):
        skips = []
        for l, block in enumerate(self.enc):
            if l > 0:
                x = torch.max_pool2d(x, 2)
            x = block(x)
            if l < self.depth:
                skips.append(x)
        for l in reversed(range(self.depth)):
            x = self.dec[l](torch.cat([up2(x), skips[l]], dim=1))
        return self.head(x)

    def forward(self, x):
        return torch.softmax(self.logits(x), dim=1)


def save_florast(model: UNet, path, *, in_channels, classes, base, depth, mean, std,
                 pixel_size=None, tile=None):
    """Guarda pesos + metadatos FloRast en un safetensors."""
    import json
    from safetensors.torch import save_file

    sd = {k: v.detach().float().contiguous() for k, v in model.state_dict().items()
          if not k.endswith("num_batches_tracked")}
    meta = {
        "arch": "unet", "version": 1, "in_channels": in_channels, "classes": classes,
        "base": base, "depth": depth, "mean": mean, "std": std,
        "pixel_size": pixel_size, "tile": tile,
    }
    save_file(sd, str(path), metadata={"florast": json.dumps(meta)})
