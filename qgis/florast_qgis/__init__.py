# FloRast, complemento de QGIS. Copyright (C) 2026 Felipe Flores.
# SPDX-License-Identifier: GPL-2.0-or-later
"""Complemento de QGIS de FloRast: proveedor de Processing."""


def classFactory(iface):  # noqa: N802 (nombre exigido por QGIS)
    from .plugin import FloRastPlugin

    return FloRastPlugin(iface)
