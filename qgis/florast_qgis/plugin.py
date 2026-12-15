# FloRast, complemento de QGIS. Copyright (C) 2026 Felipe Flores.
# SPDX-License-Identifier: GPL-2.0-or-later
"""Registro del proveedor de Processing de FloRast."""

from qgis.core import QgsApplication

from .provider import FloRastProvider


class FloRastPlugin:
    def __init__(self, iface=None):
        self.iface = iface
        self.provider = None

    def initProcessing(self):  # noqa: N802
        self.provider = FloRastProvider()
        QgsApplication.processingRegistry().addProvider(self.provider)

    def initGui(self):  # noqa: N802
        self.initProcessing()

    def unload(self):
        if self.provider is not None:
            QgsApplication.processingRegistry().removeProvider(self.provider)
            self.provider = None
