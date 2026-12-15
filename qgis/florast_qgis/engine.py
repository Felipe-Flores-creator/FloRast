# FloRast, complemento de QGIS. Copyright (C) 2026 Felipe Flores.
# SPDX-License-Identifier: GPL-2.0-or-later
"""Carga del motor FloRast (paquete de Python ``florast``) sin que un fallo
de importación afecte a QGIS.

Busca, en orden: un ``florast`` ya instalado en el Python de QGIS, y la copia
incluida en la carpeta ``ext/`` del complemento.
"""

import os
import sys

_cache = None


def load_florast():
    """Devuelve ``(módulo, None)`` o ``(None, mensaje de error)``. Nunca
    lanza excepciones."""
    global _cache
    if _cache is not None:
        return _cache
    try:
        import florast  # noqa: F401

        _cache = (sys.modules["florast"], None)
        return _cache
    except Exception as first:  # noqa: BLE001 (cualquier fallo se informa)
        ext = os.path.join(os.path.dirname(os.path.abspath(__file__)), "ext")
        if os.path.isdir(ext) and ext not in sys.path:
            sys.path.insert(0, ext)
            try:
                import florast  # noqa: F401

                _cache = (sys.modules["florast"], None)
                return _cache
            except Exception as second:  # noqa: BLE001
                first = second
        _cache = (
            None,
            "No se pudo cargar el motor FloRast ({}: {}). Instale el paquete "
            "'florast' en el Python de QGIS o reinstale el complemento.".format(
                type(first).__name__, first
            ),
        )
        return _cache
