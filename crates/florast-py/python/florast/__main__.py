# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Órdenes de FloRast para la terminal: ``python -m florast --help``."""

import argparse
import sys

import florast


def _names(text):
    return [t.strip() for t in text.split(",") if t.strip()]


def _bands(text):
    v = [int(t) for t in text.split(",")]
    return v[0] if len(v) == 1 else v


def main(argv=None):
    p = argparse.ArgumentParser(prog="python -m florast",
                                description="FloRast: panel para etiquetar imágenes.")
    p.add_argument("--version", action="version", version=florast.__version__)
    sub = p.add_subparsers(dest="command", required=True, metavar="orden")
    for name, what in (("label-segmentation", "dibujar polígonos, para entrenar segmentación"),
                       ("label-detection", "dibujar cajas, para entrenar detección")):
        c = sub.add_parser(name, help=what, description=what.capitalize() + ".")
        c.add_argument("raster", help="imagen: GeoTIFF o COG, ruta o dirección web")
        c.add_argument("output", nargs="?",
                       help="GeoJSON de etiquetas (por defecto, <imagen>_etiquetas.geojson); "
                            "si existe, se abre para corregirlo")
        c.add_argument("--classes", type=_names, metavar="A,B", help="clases, separadas por comas")
        c.add_argument("--class-property", default="clase", metavar="NOMBRE",
                       help="atributo que guarda la clase (por defecto, clase)")
        c.add_argument("--bands", type=_bands, metavar="R,G,B",
                       help="bandas que se muestran, desde 1 (por ejemplo 4,3,2)")
        c.add_argument("--no-browser", action="store_true",
                       help="no abrir el navegador, solo mostrar la dirección")
    a = p.parse_args(argv)
    label = (florast.label_detection if a.command == "label-detection"
             else florast.label_segmentation)
    try:
        s = label(a.raster, a.output, a.classes, class_property=a.class_property,
                  bands=a.bands, open_browser=not a.no_browser)
    except florast.FloRastError as e:
        print(f"Error: {e}", file=sys.stderr)
        return 1
    print(f"Panel de etiquetado: {s.url}\nPulse «Terminar» en el panel, o Ctrl+C aquí, "
          "para cerrar. Lo dibujado se guarda solo.", flush=True)
    try:
        r = s.result()
    except KeyboardInterrupt:
        print(f"Panel cerrado. Etiquetas: {s.output}")
        return 130
    print(f"{r['objects']} objetos en {r['output']}")
    for name, n in r["classes"].items():
        print(f"  {name}: {n}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
