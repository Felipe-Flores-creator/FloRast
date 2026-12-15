# FloRast, complemento de QGIS. Copyright (C) 2026 Felipe Flores.
# SPDX-License-Identifier: GPL-2.0-or-later
"""Proveedor de Processing de FloRast."""

from qgis.core import QgsProcessingProvider

from .algorithms import CompositeAlgorithm, ZonalStatsAlgorithm
from .engine import load_florast


class FloRastProvider(QgsProcessingProvider):
    def id(self):
        return "florast"

    def name(self):
        return "FloRast"

    def longName(self):  # noqa: N802
        florast, _ = load_florast()
        version = getattr(florast, "__version__", None) if florast else None
        return f"FloRast {version}" if version else "FloRast (motor no instalado)"

    def loadAlgorithms(self):  # noqa: N802
        self.addAlgorithm(CompositeAlgorithm())
        self.addAlgorithm(ZonalStatsAlgorithm())
