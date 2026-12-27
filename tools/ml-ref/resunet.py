# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""U-Net con encoder ResNet de referencia, idéntica a `crates/florast-ml/src/resunet.rs`.

El encoder es `torchvision.models.resnet18/34` sin `avgpool` ni `fc`, con
sus nombres (`encoder.conv1`, `encoder.layer1.0.conv1`...), así que los
pesos preentrenados de torchvision se cargan directo.
"""

import torch
from torch import nn
from torchvision.models import resnet18, resnet34

from unet import DoubleConv, up2

DEC = [(512 + 256, 256), (256 + 128, 128), (128 + 64, 64), (64 + 64, 64), (64, 32)]


class ResUNet(nn.Module):
    def __init__(self, classes: int, resnet: int = 18):
        super().__init__()
        enc = {18: resnet18, 34: resnet34}[resnet](weights=None)
        del enc.avgpool, enc.fc
        self.encoder = enc
        self.dec = nn.ModuleList([DoubleConv(i, o) for i, o in DEC])
        self.head = nn.Conv2d(32, classes, 1)

    def logits(self, x):
        e = self.encoder
        c1 = e.relu(e.bn1(e.conv1(x)))
        c2 = e.layer1(e.maxpool(c1))
        c3 = e.layer2(c2)
        c4 = e.layer3(c3)
        c5 = e.layer4(c4)
        y = c5
        for k, skip in enumerate([c4, c3, c2, c1, None]):
            y = up2(y)
            if skip is not None:
                y = torch.cat([y, skip], dim=1)
            y = self.dec[k](y)
        return self.head(y)

    def forward(self, x):
        return torch.softmax(self.logits(x), dim=1)


def state(model):
    return {k: v.detach().float().contiguous() for k, v in model.state_dict().items()
            if not k.endswith("num_batches_tracked")}
