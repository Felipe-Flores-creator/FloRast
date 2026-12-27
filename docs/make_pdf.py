# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Genera docs/FloRast_y_GDAL.pdf (explicativo, en español).

Uso: python docs/make_pdf.py docs/FloRast_y_GDAL.pdf  (necesita reportlab y las fuentes
Segoe UI y Consolas de Windows).
"""

import sys

from reportlab.graphics.shapes import Circle, Drawing, Line, Polygon, Rect, String
from reportlab.lib import colors
from reportlab.lib.enums import TA_CENTER, TA_LEFT
from reportlab.lib.pagesizes import A4
from reportlab.lib.styles import ParagraphStyle
from reportlab.lib.units import mm
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont
from reportlab.platypus import (
    BaseDocTemplate,
    Image,
    Frame,
    KeepTogether,
    NextPageTemplate,
    PageBreak,
    PageTemplate,
    Paragraph,
    Preformatted,
    Spacer,
    Table,
    TableStyle,
)

OUT = sys.argv[1]
IMG = __import__("os").path.join(__import__("os").path.dirname(__file__), "img")
F = r"C:\Windows\Fonts"
pdfmetrics.registerFont(TTFont("Segoe", F + r"\segoeui.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-B", F + r"\segoeuib.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-I", F + r"\segoeuii.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-SB", F + r"\seguisb.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-L", F + r"\segoeuil.ttf"))
pdfmetrics.registerFont(TTFont("Mono", F + r"\consola.ttf"))
pdfmetrics.registerFontFamily("Segoe", normal="Segoe", bold="Segoe-B", italic="Segoe-I", boldItalic="Segoe-B")

# Paleta oscura: fondo negro, texto claro y los colores de la flor como acentos.
BG = colors.HexColor("#0B0E10")         # fondo de las páginas
INK = colors.HexColor("#E9EDF0")        # texto
MUTED = colors.HexColor("#9AA6AE")
GREEN = colors.HexColor("#4CC38A")      # FloRast
GREEN_D = colors.HexColor("#24734E")    # fondos con texto blanco
GREEN_L = colors.HexColor("#13261C")
BLUE = colors.HexColor("#5AA9E6")       # GDAL
BLUE_D = colors.HexColor("#2B6496")
BLUE_L = colors.HexColor("#122131")
AMBER = colors.HexColor("#F2B84B")
AMBER_L = colors.HexColor("#2A2213")
RULE = colors.HexColor("#2C353B")
ROW = colors.HexColor("#161B1F")
HEAD = colors.HexColor("#232B31")       # encabezado de tablas
# Un color por pétalo: verde, rojo, dorado, azul, morado y naranjo (y versiones oscuras).
PETALS = [colors.HexColor(c) for c in ("#4CC38A", "#E5484D", "#F2B84B", "#5AA9E6", "#A78BFA", "#F28C4B")]
PETALS_D = [colors.HexColor(c) for c in ("#24734E", "#A8302F", "#9A6B12", "#2B6496", "#5E4BA8", "#A55420")]

W, H = A4
M = 20 * mm
CW = W - 2 * M

ss = {}
ss["body"] = ParagraphStyle("body", fontName="Segoe", fontSize=10, leading=14.5, textColor=INK, spaceAfter=6)
ss["lead"] = ParagraphStyle("lead", parent=ss["body"], fontName="Segoe-L", fontSize=12.5, leading=18, spaceAfter=10)
ss["h1"] = ParagraphStyle("h1", fontName="Segoe-SB", fontSize=19, leading=24, textColor=INK, spaceBefore=16, spaceAfter=8, keepWithNext=1)
ss["h2"] = ParagraphStyle("h2", fontName="Segoe-SB", fontSize=13, leading=17, textColor=GREEN, spaceBefore=10, spaceAfter=5, keepWithNext=1)
ss["kicker"] = ParagraphStyle("kicker", fontName="Segoe-B", fontSize=8.5, leading=11, textColor=GREEN, spaceAfter=2)
ss["cell"] = ParagraphStyle("cell", fontName="Segoe", fontSize=8.6, leading=11.4, textColor=INK)
ss["cellh"] = ParagraphStyle("cellh", parent=ss["cell"], fontName="Segoe-B", textColor=colors.white)
ss["note"] = ParagraphStyle("note", fontName="Segoe-I", fontSize=8.3, leading=11, textColor=MUTED, spaceAfter=6)
ss["bullet"] = ParagraphStyle("bullet", parent=ss["body"], leftIndent=12, bulletIndent=2, spaceAfter=3)
ss["code"] = ParagraphStyle("code", fontName="Mono", fontSize=7.6, leading=9.8, textColor=INK)
ss["box"] = ParagraphStyle("box", parent=ss["body"], fontSize=9.5, leading=13.5, spaceAfter=0)


def P(t, s="body"):
    return Paragraph(t, ss[s])


def bullets(items):
    return [Paragraph(i, ss["bullet"], bulletText="•") for i in items]


def table(rows, widths, head_color=HEAD, first_col_bold=True):
    data = []
    for r, row in enumerate(rows):
        out = []
        for c, v in enumerate(row):
            if r == 0:
                out.append(P(v, "cellh"))
            elif c == 0 and first_col_bold:
                out.append(P(f"<b>{v}</b>", "cell"))
            else:
                out.append(P(v, "cell"))
        data.append(out)
    t = Table(data, colWidths=[w * CW for w in widths], repeatRows=1)
    st = [
        ("BACKGROUND", (0, 0), (-1, 0), head_color),
        ("VALIGN", (0, 0), (-1, -1), "TOP"),
        ("TOPPADDING", (0, 0), (-1, -1), 4),
        ("BOTTOMPADDING", (0, 0), (-1, -1), 4),
        ("LEFTPADDING", (0, 0), (-1, -1), 5),
        ("RIGHTPADDING", (0, 0), (-1, -1), 5),
        ("LINEBELOW", (0, 0), (-1, -1), 0.4, RULE),
    ]
    for r in range(1, len(rows)):
        if r % 2 == 0:
            st.append(("BACKGROUND", (0, r), (-1, r), ROW))
    t.setStyle(TableStyle(st))
    return t


def compare_table(rows, widths=(0.24, 0.38, 0.38)):
    """Tabla tema | GDAL | FloRast con encabezados de color."""
    t = table(rows, widths)
    t.setStyle(TableStyle([
        ("BACKGROUND", (1, 0), (1, 0), BLUE_D),
        ("BACKGROUND", (2, 0), (2, 0), GREEN_D),
    ]))
    return t


def box(flowables, bg=GREEN_L, edge=GREEN):
    t = Table([[flowables]], colWidths=[CW])
    t.setStyle(TableStyle([
        ("BACKGROUND", (0, 0), (-1, -1), bg),
        ("LINEBEFORE", (0, 0), (0, -1), 3, edge),
        ("LEFTPADDING", (0, 0), (-1, -1), 10),
        ("RIGHTPADDING", (0, 0), (-1, -1), 10),
        ("TOPPADDING", (0, 0), (-1, -1), 8),
        ("BOTTOMPADDING", (0, 0), (-1, -1), 8),
    ]))
    return t


def stats(items):
    """Cifras grandes en fila: [(cifra, texto)]."""
    cells = []
    for big, small in items:
        cells.append([
            Paragraph(big, ParagraphStyle("big", fontName="Segoe-SB", fontSize=22, leading=26, textColor=GREEN, alignment=TA_CENTER)),
            Paragraph(small, ParagraphStyle("small", fontName="Segoe", fontSize=8.5, leading=11, textColor=MUTED, alignment=TA_CENTER)),
        ])
    t = Table([cells], colWidths=[CW / len(items)] * len(items))
    t.setStyle(TableStyle([
        ("VALIGN", (0, 0), (-1, -1), "TOP"),
        ("BACKGROUND", (0, 0), (-1, -1), ROW),
        ("LINEAFTER", (0, 0), (-2, -1), 0.6, RULE),
        ("TOPPADDING", (0, 0), (-1, -1), 8),
        ("BOTTOMPADDING", (0, 0), (-1, -1), 8),
    ]))
    return t


def pipeline():
    """Diagrama del flujo que hace FloRast."""
    steps = [
        ("Catálogo STAC", "búsqueda por región\ny fechas"),
        ("COG en la nube", "solo las teselas\nnecesarias"),
        ("Reproyección\ny mosaico", "grilla común,\nvarias zonas UTM"),
        ("Índice +\nmáscara", "NDVI, NDWI, NBR, EVI;\nnubes con SCL"),
        ("Resumen\ntemporal", "mediana, media,\npercentiles…"),
        ("COG de\nsalida", "escritura\natómica"),
    ]
    n = len(steps)
    gap = 7
    bw = (CW - gap * (n - 1)) / n
    bh = 34
    d = Drawing(CW, 118)
    y = 62
    for i, (t, sub) in enumerate(steps):
        x = i * (bw + gap)
        d.add(Rect(x, y, bw, bh, rx=4, ry=4, fillColor=PETALS_D[i % 6], strokeColor=None))
        lines = t.split("\n")
        for k, ln in enumerate(lines):
            yy = y + bh / 2 + (len(lines) - 1) * 5 - k * 10 - 3
            d.add(String(x + bw / 2, yy, ln, fontName="Segoe-SB", fontSize=8.4, fillColor=colors.white, textAnchor="middle"))
        for k, ln in enumerate(sub.split("\n")):
            d.add(String(x + bw / 2, y - 12 - k * 9.5, ln, fontName="Segoe", fontSize=7.2, fillColor=MUTED, textAnchor="middle"))
        if i < n - 1:
            ax = x + bw + 1
            d.add(Polygon([ax, y + bh / 2 + 4, ax + gap - 2, y + bh / 2, ax, y + bh / 2 - 4], fillColor=MUTED, strokeColor=None))
    # Banda inferior: lo que corre en todo el flujo
    d.add(Rect(0, 4, CW, 22, rx=3, ry=3, fillColor=AMBER_L, strokeColor=None))
    d.add(String(CW / 2, 12, "Todo por bloques de 512 × 512 px  ·  un solo límite de memoria  ·  cancelable en milisegundos  ·  fuera del hilo de QGIS",
                 fontName="Segoe-SB", fontSize=8, fillColor=AMBER, textAnchor="middle"))
    return d


def memory_chart():
    """Barras: GDAL + NumPy (calculado) frente a FloRast (medido)."""
    d = Drawing(CW, 118)
    left = 150
    maxv = 3200.0
    scale = (CW - left - 60) / maxv
    rows = [
        ("Script GDAL + NumPy", "solo los arreglos de 20 días, calculado", 3120, BLUE, True),
        ("FloRast, presupuesto", "límite fijado por el usuario", 256, AMBER, False),
        ("FloRast, pico real", "medido con asignador instrumentado", 217.5, GREEN, False),
    ]
    y = 92
    for name, sub, v, col, hatched in rows:
        d.add(String(0, y + 9, name, fontName="Segoe-SB", fontSize=8.6, fillColor=INK))
        d.add(String(0, y - 1, sub, fontName="Segoe", fontSize=7, fillColor=MUTED))
        w = v * scale
        if hatched:
            d.add(Rect(left, y - 2, w, 18, fillColor=BLUE_L, strokeColor=col, strokeWidth=1, strokeDashArray=[3, 2]))
            label = "> 3 GB (calculado)"
        else:
            d.add(Rect(left, y - 2, w, 18, fillColor=col, strokeColor=None))
            label = f"{v:g} MiB".replace(".", ",")
        d.add(String(left + w + 5, y + 3, label, fontName="Segoe-B", fontSize=8.6, fillColor=col))
        y -= 32
    d.add(Line(left, 0, left, 114, strokeColor=RULE, strokeWidth=0.6))
    return d


def books():
    """Analogía: fotocopiar el libro entero frente a leer página a página."""
    d = Drawing(CW, 150)
    half = CW / 2 - 8
    # Izquierda: todo a la vez
    d.add(String(0, 140, "Forma habitual: todo a la vez", fontName="Segoe-SB", fontSize=9.5, fillColor=BLUE))
    d.add(Rect(0, 22, half, 100, fillColor=BLUE_L, strokeColor=BLUE, strokeWidth=0.8))
    d.add(String(half / 2, 126, "memoria del equipo", fontName="Segoe", fontSize=7.5, fillColor=MUTED, textAnchor="middle"))
    for i in range(6):
        for j in range(4):
            d.add(Rect(8 + i * 30, 30 + j * 22, 26, 18, fillColor=BLUE, strokeColor=None))
    d.add(Rect(8 + 6 * 30, 30, 26, 84, fillColor=colors.HexColor("#C0392B"), strokeColor=None))
    d.add(String(half / 2, 8, "La memoria crece con el área: si no cabe, el programa se cae",
                 fontName="Segoe-I", fontSize=7.6, fillColor=MUTED, textAnchor="middle"))
    # Derecha: por bloques
    x0 = half + 16
    d.add(String(x0, 140, "FloRast: un pétalo a la vez", fontName="Segoe-SB", fontSize=9.5, fillColor=GREEN))
    for i in range(6):
        for j in range(4):
            done = (j * 6 + i) < 14
            d.add(Rect(x0 + i * 24, 50 + j * 18, 21, 15, fillColor=GREEN if done else ROW,
                       strokeColor=RULE, strokeWidth=0.4))
    d.add(String(x0 + 72, 40, "pétalos = bloques de 512 × 512 px", fontName="Segoe", fontSize=7.2, fillColor=MUTED, textAnchor="middle"))
    bx = x0 + 160
    d.add(Rect(bx, 50, half - 160, 54, fillColor=AMBER_L, strokeColor=AMBER, strokeWidth=0.8))
    d.add(String(bx + (half - 160) / 2, 108, "límite fijo (p. ej. 256 MB)", fontName="Segoe", fontSize=7.2, fillColor=AMBER, textAnchor="middle"))
    for k in range(3):
        d.add(Rect(bx + 8 + k * 22, 62, 18, 15, fillColor=GREEN, strokeColor=None))
    d.add(String(x0 + half / 2 - 8, 8, "La memoria no depende del área: solo cambia el tiempo",
                 fontName="Segoe-I", fontSize=7.6, fillColor=MUTED, textAnchor="middle"))
    return d


GOLD = colors.HexColor("#F2B84B")
RED = colors.HexColor("#E5534B")
CENTER = colors.HexColor("#FFF1C9")    # centro de la flor
RAW = colors.HexColor("#3A444B")       # pétalo sin procesar (gris)


def flower_cells(petals=6, rc=2.7, pr=6.0, ry=4.1, rx=2.7, extent=11):
    """Flor hecha de píxeles: [(i, j, tipo, pétalo)], tipo 'c' (centro) o 'p' (pétalo)."""
    import math
    step = 360 / petals
    out = []
    for i in range(-extent, extent + 1):
        for j in range(-extent, extent + 1):
            r = math.hypot(i, j)
            if r <= rc:
                out.append((i, j, "c", -1))
                continue
            ang = math.degrees(math.atan2(j, i))
            k = round((ang - 90) / step) % petals
            a = math.radians(90 + k * step)
            along = i * math.cos(a) + j * math.sin(a)
            across = -i * math.sin(a) + j * math.cos(a)
            if ((along - pr) / ry) ** 2 + (across / rx) ** 2 <= 1:
                out.append((i, j, "p", k))
    return out


def petal_axis(k, petals=6, pr=6.0):
    import math
    a = math.radians(90 + k * 360 / petals)
    return pr * math.cos(a), pr * math.sin(a)


def draw_flower(d, cx, cy, cell, state=None, stem=False, only=None, shift=None, outline_removed=True):
    """Dibuja la flor de píxeles. state[k] ∈ {'p','done','gone','pending'}."""
    state = state or {}
    if stem:
        for j in range(-20, -9):
            d.add(Rect(cx - cell / 2 + 0.4, cy + j * cell - cell / 2 + 0.4, cell - 0.8, cell - 0.8, fillColor=GREEN, strokeColor=None))
        for i, j in [(1, -15), (2, -15), (3, -15), (2, -14), (3, -14), (4, -14), (4, -13),
                     (-1, -18), (-2, -18), (-3, -18), (-2, -17), (-3, -17), (-4, -17), (-4, -16)]:
            d.add(Rect(cx + i * cell - cell / 2 + 0.4, cy + j * cell - cell / 2 + 0.4, cell - 0.8, cell - 0.8,
                       fillColor=colors.HexColor("#4AA37B"), strokeColor=None))
    for i, j, kind, k in flower_cells():
        if only is not None and (kind == "c" or k not in only):
            continue
        st = "c" if kind == "c" else state.get(k, "p")
        if st == "gone" and not outline_removed:
            continue
        x, y = i, j
        if shift and k in shift:
            x, y = x + shift[k][0], y + shift[k][1]
        col = PETALS[k] if k >= 0 else CENTER
        fill, stroke = {"c": (CENTER, None), "p": (col, None), "done": (col, None),
                        "gone": (BG, RULE), "pending": (RAW, None)}[st]
        d.add(Rect(cx + x * cell - cell / 2 + 0.4, cy + y * cell - cell / 2 + 0.4, cell - 0.8, cell - 0.8,
                   fillColor=fill, strokeColor=stroke, strokeWidth=0.4))


def arrow(d, x1, y, x2, col=MUTED):
    d.add(Line(x1, y, x2 - 5, y, strokeColor=col, strokeWidth=1.2))
    d.add(Polygon([x2 - 6, y + 4, x2, y, x2 - 6, y - 4], fillColor=col, strokeColor=None))


def name_figure():
    """El nombre: FLOR + RAST(ER), con una flor hecha de píxeles."""
    d = Drawing(CW, 150)
    draw_flower(d, 70, 100, 3.5, stem=True)
    x0 = 165
    fs = 46
    parts = [("Flo", GREEN), ("R", INK), ("ast", BLUE)]
    x = x0
    pos = []
    for t, col in parts:
        w = pdfmetrics.stringWidth(t, "Segoe-SB", fs)
        d.add(String(x, 70, t, fontName="Segoe-SB", fontSize=fs, fillColor=col))
        pos.append((x, x + w))
        x += w
    r0, r1 = pos[1]
    # Llave de arriba: FLOR (de F hasta la R)
    top = 118
    d.add(Line(pos[0][0], top, r1, top, strokeColor=GREEN, strokeWidth=1.4))
    d.add(Line(pos[0][0], top, pos[0][0], top - 6, strokeColor=GREEN, strokeWidth=1.4))
    d.add(Line(r1, top, r1, top - 6, strokeColor=GREEN, strokeWidth=1.4))
    d.add(String((pos[0][0] + r1) / 2, top + 6, "FLOR", fontName="Segoe-B", fontSize=11, fillColor=GREEN, textAnchor="middle"))
    # Llave de abajo: RAST (de la R hasta el final)
    bot = 58
    d.add(Line(r0, bot, pos[2][1], bot, strokeColor=BLUE, strokeWidth=1.4))
    d.add(Line(r0, bot, r0, bot + 6, strokeColor=BLUE, strokeWidth=1.4))
    d.add(Line(pos[2][1], bot, pos[2][1], bot + 6, strokeColor=BLUE, strokeWidth=1.4))
    d.add(String((r0 + pos[2][1]) / 2, bot - 14, "RAST(ER)", fontName="Segoe-B", fontSize=11, fillColor=BLUE, textAnchor="middle"))
    # Explicación a la derecha
    tx = pos[2][1] + 28
    lines = [
        (GREEN, "Flor:", "como una flor en la fotosíntesis,"),
        (None, "", "transforma la luz en algo útil"),
        (None, "", "(ver el dibujo de abajo)."),
        (BLUE, "Rast:", "de ráster, una imagen hecha de"),
        (None, "", "píxeles (cuadraditos con un valor),"),
        (None, "", "como la flor de la izquierda."),
    ]
    y = 112
    for col, head, txt in lines:
        if head:
            y -= 8
            d.add(String(tx, y, head, fontName="Segoe-B", fontSize=9.5, fillColor=col))
        d.add(String(tx + 30, y, txt, fontName="Segoe", fontSize=9, fillColor=INK))
        y -= 12.5
    d.add(String(70, 16, "una flor hecha de píxeles", fontName="Segoe-I", fontSize=7.5, fillColor=MUTED, textAnchor="middle"))
    return d


def photosynthesis_figure():
    """El nombre: fotosíntesis de una flor frente a lo que hace FloRast."""
    d = Drawing(CW, 176)
    x0, bw, gap = 66, 122, 22
    colx = [x0 + k * (bw + gap) for k in range(3)]
    heads = [("Recibe luz", AMBER), ("La transforma", GREEN), ("Entrega algo útil", BLUE)]
    for (t, col), x in zip(heads, colx):
        d.add(String(x + bw / 2, 164, t, fontName="Segoe-SB", fontSize=9, fillColor=col, textAnchor="middle"))
    rows = [
        ("Una flor", 104, ["Luz del sol"], ["Fotosíntesis", "en sus hojas"], ["Energía para", "crecer y vivir"]),
        ("FloRast", 28, ["Luz medida por", "satélites (ráster)"], ["Cálculo por", "bloques"],
         ["NDVI, mapas sin", "nubes, estadísticas"]),
    ]
    bh = 44
    for r, (name, y, a, b, c) in enumerate(rows):
        d.add(String(0, y + bh / 2 - 3, name, fontName="Segoe-SB", fontSize=9.5, fillColor=INK))
        for k, (bx, txt) in enumerate(zip(colx, (a, b, c))):
            edge = [AMBER, GREEN, BLUE][k]
            d.add(Rect(bx, y, bw, bh, rx=5, ry=5, fillColor=[AMBER_L, GREEN_L, BLUE_L][k], strokeColor=edge, strokeWidth=0.9))
            tx = bx + bw / 2 + (10 if k == 0 else 0)
            for i, ln in enumerate(txt):
                yy = y + bh / 2 + (len(txt) - 1) * 5.5 - i * 11 - 3
                d.add(String(tx, yy, ln, fontName="Segoe-SB" if i == 0 else "Segoe", fontSize=8.6,
                             fillColor=INK, textAnchor="middle"))
            if k < 2:
                arrow(d, bx + bw + 3, y + bh / 2, bx + bw + gap - 3, edge)
        # Ícono dentro de la primera caja: sol o satélite
        ix, iy = colx[0] + 14, y + bh / 2
        if r == 0:
            d.add(Circle(ix, iy, 6.5, fillColor=GOLD, strokeColor=None))
        else:
            d.add(Rect(ix - 3.5, iy - 3.5, 7, 7, fillColor=MUTED, strokeColor=None))
            d.add(Rect(ix - 11, iy - 1.6, 6.5, 3.2, fillColor=BLUE, strokeColor=None))
            d.add(Rect(ix + 4.5, iy - 1.6, 6.5, 3.2, fillColor=BLUE, strokeColor=None))
    d.add(Rect(0, 0, CW, 18, rx=3, ry=3, fillColor=GREEN_L, strokeColor=None))
    d.add(String(CW / 2, 6, "Coincidencia: el NDVI, el índice que más calcula FloRast, mide qué tan activa está la "
                 "vegetación, es decir, cuánta fotosíntesis hace", fontName="Segoe-SB", fontSize=7.6, fillColor=GREEN,
                 textAnchor="middle"))
    return d


def petal_process():
    """Pétalo por pétalo: sacar, procesar dentro del límite, armar el resultado."""
    d = Drawing(CW, 190)
    cell = 3.0
    pw = CW / 4
    cy = 112
    titles = [("1. La imagen completa", "queda en el disco o la nube;", "no se carga entera"),
              ("2. Se saca un pétalo", "un bloque de 512 × 512 px", ""),
              ("3. Se procesa ese pétalo", "índice, nubes, resumen…", "dentro del límite de memoria"),
              ("4. El resultado se arma", "pétalo por pétalo y se", "guarda en el archivo final")]
    for n, (t, s1, s2) in enumerate(titles):
        x = n * pw + pw / 2
        d.add(String(x, 178, t, fontName="Segoe-SB", fontSize=8.8, fillColor=INK, textAnchor="middle"))
        d.add(String(x, 44, s1, fontName="Segoe", fontSize=7.4, fillColor=MUTED, textAnchor="middle"))
        d.add(String(x, 34, s2, fontName="Segoe", fontSize=7.4, fillColor=MUTED, textAnchor="middle"))
    # 1: flor entera
    raw = {k: "pending" for k in range(6)}
    draw_flower(d, pw / 2, cy, cell, state=raw)
    # 2: el pétalo de arriba se separa
    draw_flower(d, pw * 1.5, cy - 14, cell, state={**raw, 0: "gone"})
    draw_flower(d, pw * 1.5, cy - 14, cell, only={0}, shift={0: (0, 8)}, state=raw)
    # 3: el pétalo, procesado, dentro de la caja de memoria
    bx, bw, bh = pw * 2 + 14, pw - 28, 92
    d.add(Rect(bx, cy - 52, bw, bh, rx=4, ry=4, fillColor=AMBER_L, strokeColor=AMBER, strokeWidth=0.9, strokeDashArray=[3, 2]))
    d.add(String(bx + bw / 2, cy + 28, "memoria con límite", fontName="Segoe-SB", fontSize=7.4, fillColor=AMBER, textAnchor="middle"))
    ax, ay = petal_axis(0)
    big = 5.0
    draw_flower(d, pw * 2.5 - ax * big, cy - 12 - ay * big, big, only={0}, state={0: "done"})
    # 4: resultado parcial
    draw_flower(d, pw * 3.5, cy, cell, state={0: "done", 1: "done", 2: "done", 3: "pending", 4: "pending", 5: "pending"})
    for n in range(3):
        arrow(d, (n + 1) * pw - 16, cy, (n + 1) * pw + 12)
    # Leyenda
    d.add(Rect(0, 2, CW, 20, rx=3, ry=3, fillColor=GREEN_L, strokeColor=None))
    d.add(String(CW / 2, 9, "Gris: dato sin procesar. Color: ya procesado. En memoria hay solo unos pocos pétalos a la vez",
                 fontName="Segoe-SB", fontSize=8, fillColor=GREEN, textAnchor="middle"))
    return d


def zonal_figure():
    """Estadísticas por polígono: valores del ráster, polígonos y tabla calculada con esos mismos valores."""
    import math
    nx, ny, cell = 16, 11, 10.5
    ox, oy = 0, 12
    vals = [[round(0.25 + 0.55 * (0.5 + 0.5 * math.sin(i / 3.1 + j / 4.3)) * (0.6 + 0.4 * math.cos(j / 3.7 - i / 7)), 2)
             for i in range(nx)] for j in range(ny)]
    shades = ["#F1F7EE", "#D4EAC8", "#B3DBA0", "#8CC878", "#62B055", "#3E8F3B", "#24702E"]
    d = Drawing(CW, ny * cell + 30)
    for j in range(ny):
        for i in range(nx):
            v = vals[j][i]
            col = shades[min(6, max(0, int((v - 0.2) / 0.6 * 7)))]
            d.add(Rect(ox + i * cell, oy + j * cell, cell, cell, fillColor=colors.HexColor(col), strokeColor=BG, strokeWidth=0.4))
    polys = {
        "A": [(0.6, 0.8), (6.4, 1.2), (5.6, 6.2), (1.2, 5.4)],
        "B": [(7.4, 4.6), (14.6, 3.2), (15.2, 9.6), (9.0, 10.2)],
        "C": [(2.2, 6.8), (6.8, 7.2), (5.0, 10.4)],
    }

    def inside(px, py, poly):
        c = False
        for k in range(len(poly)):
            (x1, y1), (x2, y2) = poly[k], poly[k - 1]
            if (y1 > py) != (y2 > py) and px < (x2 - x1) * (py - y1) / (y2 - y1) + x1:
                c = not c
        return c

    rows = []
    for name, poly in polys.items():
        pts = []
        for p in poly:
            pts += [ox + p[0] * cell, oy + p[1] * cell]
        d.add(Polygon(pts, fillColor=None, strokeColor=colors.HexColor("#0B0E10"), strokeWidth=1.8))
        cx = sum(p[0] for p in poly) / len(poly)
        cy_ = sum(p[1] for p in poly) / len(poly)
        d.add(Rect(ox + cx * cell - 7, oy + cy_ * cell - 7, 14, 14, rx=7, ry=7, fillColor=BG, strokeColor=INK, strokeWidth=0.8))
        d.add(String(ox + cx * cell, oy + cy_ * cell - 3.5, name, fontName="Segoe-B", fontSize=9, fillColor=INK, textAnchor="middle"))
        sel = [vals[j][i] for j in range(ny) for i in range(nx) if inside(i + 0.5, j + 0.5, poly)]
        rows.append((name, len(sel), sum(sel) / len(sel), min(sel), max(sel)))
    d.add(String(ox, 0, "ráster de NDVI (cada cuadradito es un píxel) y tres potreros", fontName="Segoe-I", fontSize=7.4, fillColor=MUTED))
    # Flecha y tabla
    gx = ox + nx * cell
    arrow(d, gx + 10, oy + ny * cell / 2, gx + 44, GREEN)
    tx = gx + 56
    cols = [("Potrero", 0), ("Píxeles", 52), ("Media", 102), ("Mín.", 148), ("Máx.", 190)]
    ty = oy + ny * cell - 14
    d.add(Rect(tx - 6, ty - 5, CW - tx + 6, 18, fillColor=GREEN_D, strokeColor=None))
    for t, dx in cols:
        d.add(String(tx + dx, ty, t, fontName="Segoe-B", fontSize=8.4, fillColor=colors.white))
    for r, (name, n, mean, mn, mx) in enumerate(rows):
        y = ty - 22 - r * 20
        if r % 2 == 0:
            d.add(Rect(tx - 6, y - 6, CW - tx + 6, 20, fillColor=ROW, strokeColor=None))
        for t, (_, dx) in zip([name, str(n), f"{mean:.2f}", f"{mn:.2f}", f"{mx:.2f}"], cols):
            d.add(String(tx + dx, y, t.replace(".", ","), fontName="Segoe-SB" if t == name else "Segoe", fontSize=8.6, fillColor=INK))
    d.add(String(tx - 6, ty - 22 - 3 * 20 - 4, "una fila por polígono (CSV), en una sola pasada", fontName="Segoe-I", fontSize=7.4, fillColor=MUTED))
    d.add(String(tx - 6, ty - 22 - 3 * 20 - 15, "también: suma y desviación estándar", fontName="Segoe-I", fontSize=7.4, fillColor=MUTED))
    return d


def isolated_figure():
    """Modo aislado: el trabajador corre en otro proceso; si falla, el programa sigue."""
    d = Drawing(CW, 120)
    bw, bh = 150, 62
    lx, rx_ = 10, CW - 160
    y = 34
    d.add(Rect(lx, y, bw, bh, rx=6, ry=6, fillColor=BLUE_L, strokeColor=BLUE, strokeWidth=1))
    d.add(String(lx + bw / 2, y + 38, "Tu programa", fontName="Segoe-SB", fontSize=10.5, fillColor=BLUE, textAnchor="middle"))
    d.add(String(lx + bw / 2, y + 23, "Python, QGIS, un servidor…", fontName="Segoe", fontSize=7.8, fillColor=MUTED, textAnchor="middle"))
    d.add(String(lx + bw / 2, y + 10, "sigue respondiendo", fontName="Segoe", fontSize=7.8, fillColor=MUTED, textAnchor="middle"))
    d.add(Rect(rx_, y, bw, bh, rx=6, ry=6, fillColor=GREEN_L, strokeColor=GREEN, strokeWidth=1))
    d.add(String(rx_ + bw / 2, y + 38, "Trabajador FloRast", fontName="Segoe-SB", fontSize=10.5, fillColor=GREEN, textAnchor="middle"))
    d.add(String(rx_ + bw / 2, y + 23, "proceso aparte, con su", fontName="Segoe", fontSize=7.8, fillColor=MUTED, textAnchor="middle"))
    d.add(String(rx_ + bw / 2, y + 10, "propio límite de memoria", fontName="Segoe", fontSize=7.8, fillColor=MUTED, textAnchor="middle"))
    # Mensajes
    arrow(d, lx + bw + 8, y + 44, rx_ - 8, BLUE)
    d.add(String(CW / 2, y + 50, "qué calcular", fontName="Segoe", fontSize=8, fillColor=BLUE, textAnchor="middle"))
    d.add(Line(rx_ - 8, y + 18, lx + bw + 13, y + 18, strokeColor=GREEN, strokeWidth=1.2))
    d.add(Polygon([lx + bw + 14, y + 22, lx + bw + 8, y + 18, lx + bw + 14, y + 14], fillColor=GREEN, strokeColor=None))
    d.add(String(CW / 2, y + 5, "avance y resultado", fontName="Segoe", fontSize=8, fillColor=GREEN, textAnchor="middle"))
    # Rayo sobre el trabajador
    zx, zy = rx_ + bw - 12, y + bh + 2
    d.add(Polygon([zx, zy + 22, zx - 9, zy + 6, zx - 2, zy + 7, zx - 7, zy - 6, zx + 7, zy + 11, zx, zy + 10, zx + 5, zy + 22],
                  fillColor=RED, strokeColor=None))
    d.add(String(rx_ + bw - 26, y + bh + 12, "si el trabajador falla…", fontName="Segoe-SB", fontSize=8, fillColor=RED, textAnchor="end"))
    d.add(String(lx, y + bh + 12, "…tu programa sigue abierto y recibe un error claro", fontName="Segoe-SB", fontSize=8, fillColor=BLUE))
    d.add(String(CW / 2, 6, "Es el “modo aislado”: el cálculo pesado nunca corre dentro de tu programa",
                 fontName="Segoe-I", fontSize=7.6, fillColor=MUTED, textAnchor="middle"))
    return d


def scale_chart():
    """Por prueba: área (crece ~200 veces) y memoria real frente al límite."""
    d = Drawing(CW, 150)
    rows = [("Pequeña", 0.52, 139, 256), ("Mediana", 9.7, 217.5, 256), ("Grande", 102, 911, 1024)]
    left, mid = 62, CW / 2 + 20
    aw = mid - left - 70           # ancho máximo de la barra de área
    mw = CW - mid - 70             # ancho máximo de la barra de memoria
    d.add(String(left, 140, "Área procesada (millones de píxeles)", fontName="Segoe-SB", fontSize=8.6, fillColor=BLUE))
    d.add(String(mid, 140, "Memoria real frente al límite fijado", fontName="Segoe-SB", fontSize=8.6, fillColor=GREEN))
    y = 104
    for k, (name, mpx, mem, lim) in enumerate(rows):
        d.add(String(0, y + 4, name, fontName="Segoe-SB", fontSize=9, fillColor=INK))
        w = max(aw * mpx / 102, 2)
        d.add(Rect(left, y, w, 14, fillColor=BLUE, strokeColor=None))
        d.add(String(left + w + 5, y + 4, f"{mpx:g} Mpx".replace(".", ","), fontName="Segoe-B", fontSize=8.4, fillColor=BLUE))
        lw = mw * lim / 1024
        d.add(Rect(mid, y, lw, 14, fillColor=None, strokeColor=AMBER, strokeWidth=0.9, strokeDashArray=[3, 2]))
        d.add(Rect(mid, y, mw * mem / 1024, 14, fillColor=PETALS[k * 2 % 6], strokeColor=None))
        d.add(String(mid + max(lw, mw * mem / 1024) + 5, y + 4, f"{mem:g} de {lim} MiB".replace(".", ","),
                     fontName="Segoe-B", fontSize=8.4, fillColor=INK))
        y -= 34
    d.add(String(mid, 18, "línea punteada: límite que fija el usuario", fontName="Segoe-I", fontSize=7.4, fillColor=AMBER))
    d.add(Rect(0, 0, CW, 12, rx=3, ry=3, fillColor=GREEN_L, strokeColor=None))
    d.add(String(CW / 2, 3, "De la pequeña a la grande: casi 200 veces más área, y la memoria siempre bajo el límite",
                 fontName="Segoe-SB", fontSize=7.8, fillColor=GREEN, textAnchor="middle"))
    return d


def stats_col(items):
    """Cifras grandes en columna: [(cifra, texto)]."""
    rows = [[Paragraph(big, ParagraphStyle("bigc", fontName="Segoe-SB", fontSize=19, leading=22, textColor=GREEN)),
             Paragraph(small, ParagraphStyle("smallc", fontName="Segoe", fontSize=8.5, leading=11, textColor=MUTED))]
            for big, small in items]
    t = Table(rows, colWidths=[0.2 * CW, 0.3 * CW])
    t.setStyle(TableStyle([("VALIGN", (0, 0), (-1, -1), "MIDDLE"), ("LINEBELOW", (0, 0), (-1, -2), 0.4, RULE),
                           ("TOPPADDING", (0, 0), (-1, -1), 5), ("BOTTOMPADDING", (0, 0), (-1, -1), 5),
                           ("LEFTPADDING", (0, 0), (-1, -1), 0)]))
    return t


def aspect_cards(items):
    """Tarjetas: (número, título, explicación simple, prueba medida)."""
    rows = []
    for n, title, simple, proof in items:
        rows.append([
            Paragraph(n, ParagraphStyle("n", fontName="Segoe-SB", fontSize=20, leading=24, textColor=GREEN, alignment=TA_CENTER)),
            [P(f"<b>{title}</b>", "body"), P(simple, "cell")],
            [P("<b>Medido</b>", "cell"), P(proof, "cell")],
        ])
    t = Table(rows, colWidths=[0.08 * CW, 0.50 * CW, 0.42 * CW])
    st = [("VALIGN", (0, 0), (-1, -1), "TOP"), ("LINEBELOW", (0, 0), (-1, -1), 0.4, RULE),
          ("TOPPADDING", (0, 0), (-1, -1), 6), ("BOTTOMPADDING", (0, 0), (-1, -1), 6),
          ("BACKGROUND", (2, 0), (2, -1), GREEN_L)]
    t.setStyle(TableStyle(st))
    return t



def paint_bg(c):
    c.setFillColor(BG)
    c.rect(0, 0, W, H, stroke=0, fill=1)


def color_strip(c, x, y, w, h):
    """Franja con los seis colores de la flor."""
    for k, col in enumerate(PETALS):
        c.setFillColor(col)
        c.rect(x + k * w / 6, y, w / 6, h, stroke=0, fill=1)


def on_page(c, doc):
    c.saveState()
    paint_bg(c)
    color_strip(c, M, H - 10 * mm, 24 * mm, 1.2 * mm)
    c.setStrokeColor(RULE)
    c.setLineWidth(0.5)
    c.line(M, 14 * mm, W - M, 14 * mm)
    c.setFont("Segoe", 7.5)
    c.setFillColor(MUTED)
    c.drawString(M, 10 * mm, "FloRast — qué es, por qué conviene y para qué sirve")
    c.drawRightString(W - M, 10 * mm, f"{doc.page}")
    c.restoreState()


def on_cover(c, doc):
    c.saveState()
    paint_bg(c)
    c.setFillColor(colors.HexColor("#12171A"))
    c.rect(0, H - 118 * mm, W, 118 * mm, stroke=0, fill=1)
    color_strip(c, 0, H - 118 * mm, W, 1.6 * mm)
    # Flor de píxeles: un pétalo ya procesado (verde claro) y otro saliendo
    s = 2.7 * mm
    fx, fy = W - 50 * mm, H - 60 * mm
    for i, j, kind, k in flower_cells():
        col = CENTER if kind == "c" else PETALS[k]
        dy = 1.2 * s if k == 0 and kind == "p" else 0
        c.setFillColor(col)
        c.rect(fx + i * s - s / 2 + 0.6, fy + j * s - s / 2 + 0.6 + dy, s - 1.2, s - 1.2, stroke=0, fill=1)
    c.setFillColor(colors.white)
    c.setFont("Segoe-SB", 40)
    c.drawString(M, H - 52 * mm, "FloRast")
    c.setFont("Segoe-L", 17)
    c.drawString(M, H - 66 * mm, "Qué es, por qué conviene")
    c.drawString(M, H - 75 * mm, "y para qué sirve (frente a GDAL y otras)")
    c.setFont("Segoe-SB", 11)
    c.drawString(M, H - 92 * mm, "Felipe Flores  ·  fundador y desarrollador")
    c.setFont("Segoe", 9.5)
    c.drawString(M, H - 104 * mm, "Documento explicativo  ·  versión 0.0.6  ·  22 de diciembre de 2026")
    c.restoreState()


doc = BaseDocTemplate(OUT, pagesize=A4, leftMargin=M, rightMargin=M, topMargin=18 * mm, bottomMargin=20 * mm,
                      title="FloRast: qué es, por qué conviene y para qué sirve", author="Felipe Flores", subject="Qué es FloRast y en qué se diferencia de GDAL")
frame_cover = Frame(M, 20 * mm, CW, H - 118 * mm - 30 * mm, id="cover")
frame = Frame(M, 20 * mm, CW, H - 38 * mm, id="body")
doc.addPageTemplates([
    PageTemplate(id="Cover", frames=[frame_cover], onPage=on_cover),
    PageTemplate(id="Body", frames=[frame], onPage=on_page),
])

S = []
# ---------------------------------------------------------------- Portada
S.append(Spacer(1, 6 * mm))
S.append(P("EN UNA FRASE", "kicker"))
S.append(P(
    "FloRast es un motor que procesa <b>imágenes satelitales grandes por pedazos</b>, dentro de un límite de "
    "memoria que pone el usuario: busca las imágenes en la nube, las junta, calcula índices como el NDVI, los "
    "resume en el tiempo, recorta con polígonos y saca estadísticas por polígono, <b>sin que el computador se "
    "quede sin memoria, sin que QGIS se congele y sin necesitar GDAL</b>.", "lead"))
S.append(Spacer(1, 3 * mm))
S.append(box([P(
    "<b>Especializado y compatible.</b> FloRast se especializa en el trabajo pesado: muchas imágenes y áreas "
    "grandes, con memoria acotada. Su resultado es un GeoTIFF normal (COG) que GDAL, QGIS o ArcGIS abren como "
    "cualquier otro ráster, así que se suma a las herramientas que ya se usan.", "box")]))
S.append(Spacer(1, 5 * mm))
S.append(P(
    "Todo lo que este documento presenta como <b>medido</b> viene de pruebas reales del proyecto (detalle en "
    "docs/STABILITY.md). Lo que es <b>cálculo</b> o diseño se dice explícitamente. Equipo de las mediciones: "
    "Windows 11, Intel i5-1240P, 7,7 GB de RAM, QGIS 4.4.0 con GDAL 3.13.3.", "note"))
S.append(NextPageTemplate("Body"))
S.append(PageBreak())

# ---------------------------------------------------------------- 1. Palabras simples
S.append(P("1  ·  FloRast en palabras simples", "h1"))
S.append(P("De dónde viene el nombre", "h2"))
S.append(P(
    "<b>FloRast</b> junta dos palabras: <b>Flor</b> y <b>Rast</b>, de <i>ráster</i>, que es una imagen hecha de "
    "píxeles (cuadraditos con un valor cada uno). La idea viene de la <b>fotosíntesis</b>: una flor recibe la luz "
    "del sol y la transforma en la energía que necesita para vivir. FloRast hace algo parecido: recibe la luz que "
    "miden los satélites, guardada en imágenes ráster, y la transforma en <b>información útil</b>: índices como el "
    "NDVI, mapas sin nubes y estadísticas por predio."))
S.append(name_figure())
S.append(Spacer(1, 2 * mm))
S.append(photosynthesis_figure())
S.append(P("Cómo lo hace: pétalo por pétalo", "h2"))
S.append(P(
    "La forma habitual de procesar una imagen satelital es ponerla <b>entera</b> sobre la mesa (la memoria del "
    "computador) y después trabajar: si no cabe, todo se cae (el programa se cierra o el computador se pone muy "
    "lento). FloRast la trabaja por partes, como los pétalos de una flor: toma <b>un pétalo a la vez</b> (un bloque "
    "de 512 × 512 píxeles), lo procesa, "
    "guarda el resultado y lo suelta. Antes de empezar, el usuario dice cuánta mesa hay, por ejemplo 256 MB, y "
    "FloRast <b>nunca usa más que eso</b>, sea la imagen chica o del tamaño de una región entera."))
S.append(Spacer(1, 2 * mm))
S.append(petal_process())
S.append(Spacer(1, 4 * mm))
S.append(KeepTogether([P("La diferencia en la memoria", "h2"), books()]))
S.append(Spacer(1, 3 * mm))
S.append(P("Qué hace hoy, paso a paso", "h2"))
S += bullets([
    "<b>Busca</b> imágenes Sentinel-2 en un catálogo de internet (STAC) por región y fechas.",
    "<b>Lee de la nube solo los pedazos</b> que necesita, sin descargar escenas completas.",
    "<b>Junta</b> las imágenes en una misma grilla, aunque vengan de zonas UTM distintas.",
    "<b>Calcula un índice</b> (NDVI, NDWI, NBR, EVI), <b>quita las nubes</b> y lo <b>resume en el tiempo</b> "
    "(por ejemplo, la mediana del verano).",
    "<b>Recorta con un polígono</b>: un predio, una comuna, una cuenca.",
    "<b>Calcula estadísticas por polígono</b>: media, mínimo, máximo, desviación… del NDVI de cada potrero.",
    "<b>Une rásters en un mosaico</b>, por ejemplo los tiles de un ortomosaico de dron. <i>(Nuevo.)</i>",
    "<b>Convierte nubes de puntos LiDAR</b> (LAS/LAZ) en modelos de superficie o de terreno. <i>(Nuevo.)</i>",
])
S.append(Spacer(1, 2 * mm))
S.append(KeepTogether([P("Todo el flujo, en una sola llamada", "h2"), pipeline()]))

# ---------------------------------------------------------------- 2. En qué es mejor
S.append(PageBreak())
S.append(P("2  ·  ¿En qué es mejor?", "h1"))
S.append(P("Comparado con GDAL, QGIS y odc-stac, FloRast sobresale en <b>seis aspectos concretos</b>, y cada uno "
           "tiene una medición detrás:"))
S.append(aspect_cards([
    ("1", "Memoria: nunca se pasa del límite",
     "Usa como máximo la memoria que se le da, aunque el área crezca. En un portátil de 8 GB se puede procesar una "
     "región completa sin partir el trabajo a mano.",
     "Región mediana con límite de 256 MiB: pico real de <b>217,5 MiB</b>. Un script de GDAL + NumPy para lo mismo "
     "necesitaría <b>más de 3 GB</b> (cálculo)."),
    ("2", "QGIS no se congela ni se cierra",
     "El trabajo pesado corre aparte. El mapa sigue respondiendo y, si el motor fallara, QGIS sigue abierto.",
     "Atraso de QGIS mientras calcula: <b>3 ms</b> (igual que sin trabajo). Al matar el motor a la fuerza, QGIS "
     "siguió funcionando."),
    ("3", "Cancelar funciona de verdad",
     "El botón “Cancelar” detiene el trabajo en cualquier etapa y no deja archivos a medias.",
     "<b>37–60 ms</b> desde QGIS, sin archivos sueltos."),
    ("4", "Todo en un paso",
     "Buscar, leer, reproyectar, quitar nubes, calcular y resumir es una sola llamada, sin archivos intermedios.",
     "296 escenas, 2 zonas UTM y 3 bandas por escena en un solo algoritmo."),
    ("5", "Mismo resultado que GDAL",
     "Cuidar la memoria no cuesta exactitud.",
     "Composición: <b>100 % idéntica bit a bit</b> a GDAL + NumPy. Estadísticas por polígono: <b>301/301</b> "
     "idénticas a GDAL + NumPy y <b>294/294</b> (válidos) a QGIS."),
    ("6", "No necesita GDAL",
     "Se instala como un paquete de Python, sin bibliotecas de C. Sirve donde GDAL es difícil de instalar.",
     "Paquete de <b>8 MB</b>. Probado en un Python sin GDAL: estadísticas de 301 polígonos en <b>0,13 s</b>."),
]))
S.append(Spacer(1, 3 * mm))
S.append(box([P(
    "<b>Y además, rápido.</b> Estadísticas de 301 polígonos: FloRast <b>0,14 s</b> dentro de QGIS, contra "
    "<b>2,58 s</b> del algoritmo nativo de QGIS y 2,3 s de GDAL + NumPy. Ortomosaico de dron: <b>1,4 s</b> contra "
    "8,4 s. Corridas únicas en el mismo equipo: sirven como orientación (detalle en la sección 4).", "box")],
    bg=AMBER_L, edge=AMBER))

# ---------------------------------------------------------------- 3. Las tres pruebas
S.append(PageBreak())
S.append(P("3  ·  Las pruebas: pequeña, mediana y grande", "h1"))
S.append(P(
    "La misma tarea en tres tamaños: la <b>mediana del NDVI del verano 2025-26 sin nubes</b>, con imágenes "
    "Sentinel-2 leídas desde la nube, en un portátil de 8 GB de RAM. El área crece <b>casi 200 veces</b> y la "
    "memoria de FloRast <b>nunca pasa del límite</b> que se le fija."))
S.append(table([
    ["Prueba", "Área", "Escenas", "Límite", "Memoria real", "Tiempo", "Resultado comparado"],
    ["Pequeña", "756 × 689 px (0,5 Mpx)", "46", "256 MiB", "<b>139 MiB</b>", "77 s",
     "<b>100 % idéntico bit a bit</b> a GDAL + NumPy y a odc-stac"],
    ["Mediana", "2856 × 3411 px (9,7 Mpx)", "92", "256 MiB", "<b>217,5 MiB</b>", "21 min",
     "Máscara idéntica a odc-stac; en la zona revisada, igual a GDAL + NumPy en 260 901 de 260 902 píxeles"],
    ["Grande", "9463 × 10776 px (102 Mpx)", "146", "1 GiB", "<b>911 MiB</b>", "38,5 min",
     "Máscara idéntica y <b>99,998 %</b> de píxeles iguales en una zona ya comparada con GDAL"],
], (0.10, 0.17, 0.10, 0.09, 0.12, 0.09, 0.33)))
S.append(Spacer(1, 3 * mm))
S.append(KeepTogether([P("El área crece; la memoria se queda bajo el límite", "h2"), scale_chart()]))
S.append(Spacer(1, 2 * mm))
# ---------------------------------------------------------------- 3 bis. Probado en grande
S.append(P("La grande: media Región de O'Higgins en 38 minutos, con 1 GB", "h2"))
mapa = Image(IMG + "/ndvi_ohiggins_oeste.png", width=0.44 * CW, height=0.44 * CW * 1078 / 946)
facts = [
    P("Mediana del NDVI del verano 2025-26 sin nubes, leída desde la nube y calculada en un portátil "
      "de 8 GB.", "body"),
    stats_col([("102 Mpx", "91 × 105 km a 10 m"), ("38,5 min", "de principio a fin"),
               ("911 MB", "memoria real usada, con límite de 1 GB")]),
    Spacer(1, 3 * mm),
    P("146 escenas Sentinel-2 de 20 días, en dos zonas UTM distintas, juntadas en una sola grilla. "
      "Una zona de esta salida que ya se había comparado contra GDAL dio la misma máscara y el "
      "<b>99,998 %</b> de los píxeles idénticos.", "cell"),
    Spacer(1, 2 * mm),
    P("Verde: vegetación activa. Café: agua (el mar a la izquierda, el embalse Rapel arriba) y "
      "suelo desnudo.", "note"),
]
lay = Table([[mapa, facts]], colWidths=[0.47 * CW, 0.53 * CW])
lay.setStyle(TableStyle([("VALIGN", (0, 0), (-1, -1), "TOP"), ("LEFTPADDING", (0, 0), (-1, -1), 0),
                         ("RIGHTPADDING", (1, 0), (1, 0), 0), ("LEFTPADDING", (1, 0), (1, 0), 8)]))
S.append(lay)
S.append(P("Tú eliges memoria y velocidad: tres perfiles o números exactos", "h2"))
speed = """import florast

motor = florast.Engine(profile="ahorro")        # 256 MB y 2 núcleos: deja el equipo libre, más lento
motor = florast.Engine(profile="equilibrado")   # por defecto: la mitad de la RAM disponible
motor = florast.Engine(profile="rapido")        # más memoria para no descargar dos veces lo mismo

motor = florast.Engine(memory_mib=1024, threads=4)   # o números exactos

florast.composite(bbox=..., datetime=..., output="ndvi.tif", engine=motor).result()"""
sp = Table([[Preformatted(speed, ss["code"])]], colWidths=[CW])
sp.setStyle(TableStyle([("BACKGROUND", (0, 0), (-1, -1), GREEN_L), ("LEFTPADDING", (0, 0), (-1, -1), 8),
                        ("TOPPADDING", (0, 0), (-1, -1), 6), ("BOTTOMPADDING", (0, 0), (-1, -1), 6)]))
S.append(sp)
S.append(Spacer(1, 2 * mm))
S.append(table([
    ["Misma zona (2094 × 1077 px, 46 escenas)", "Memoria", "Descargado", "Tiempo", "Resultado"],
    ["Con poca memoria", "512 MB", "2,5 GB", "117 s", "idéntico"],
    ["Con más memoria", "1 GB", "0,6 GB", "64 s", "idéntico"],
], (0.40, 0.14, 0.16, 0.12, 0.18)))
S.append(P("Con más memoria, FloRast guarda más pedazos de imagen y no los descarga dos veces. Con poca, "
           "tarda más, pero nunca se pasa del límite.", "note"))


S.append(Spacer(1, 4 * mm))
# ---------------------------------------------------------------- 3 ter. Dron
S.append(P("También con fotos de dron", "h2"))
S.append(P("FloRast lee ortomosaicos de dron (GeoTIFF con compresión JPEG, el formato de OpenAerialMap). "
           "Prueba: un cañaveral de 99 millones de píxeles a 9,4 cm, dividido en parcelas de 100 × 100 m."))
dron = Image(IMG + "/dron_parcelas.png", width=CW, height=CW * 591 / 1400)
S.append(KeepTogether([dron, Spacer(1, 1.5 * mm), P(
    "Cada parcela coloreada por su verdor (verde = más vegetación, rojo = suelo y caminos), calculado con "
    "las estadísticas por polígono de FloRast. Imagen: “FAZENDA_CANAVIAL_UBERABA_2026_09_09”, GJS Consultoria "
    "e Projetos, vía OpenAerialMap, licencia CC-BY 4.0.", "note")]))
S.append(table([
    ["105 parcelas, 3 bandas", "FloRast", "GDAL + NumPy"],
    ["Tiempo", "<b>1,4 s</b>", "8,4 s"],
    ["Memoria", "<b>límite de 128 MB</b>", "≈ 1 GB (imagen completa en memoria)"],
    ["Píxeles por parcela", "idénticos en las 105", "—"],
    ["Media por parcela", "diferencia máxima 0,24 %", "—"],
], (0.34, 0.33, 0.33)))
S.append(P("La pequeña diferencia viene de la compresión JPEG: cada programa la descomprime con redondeos "
           "un poco distintos (el 92,5 % de los valores sale idéntico y el resto difiere en 1 a 4 de 255). "
           "Una corrida, como orientación.", "note"))

S.append(PageBreak())
S.append(P("Los tiles de un ortomosaico, en un solo archivo", "h2"))
S.append(P("Si el ortomosaico viene partido en varios GeoTIFF georreferenciados, <b>florast.mosaic</b> los une dentro "
           "del límite de memoria. Los bordes transparentes no tapan a la imagen vecina."))
mos = """motor = florast.Engine(memory_mib=256)      # RAM que puede usar FloRast
florast.mosaic(["tile_1.tif", "tile_2.tif", "tile_3.tif"], "ortomosaico.tif", engine=motor).result()"""
mt = Table([[Preformatted(mos, ss["code"])]], colWidths=[CW])
mt.setStyle(TableStyle([("BACKGROUND", (0, 0), (-1, -1), GREEN_L), ("LEFTPADDING", (0, 0), (-1, -1), 8),
                        ("TOPPADDING", (0, 0), (-1, -1), 6), ("BOTTOMPADDING", (0, 0), (-1, -1), 6)]))
S.append(mt)
S.append(Spacer(1, 2 * mm))
S.append(table([
    ["4 tiles RGBA de 6000 × 6000 px (549 MiB sin comprimir)", "Límite 64 MiB", "Límite 128 MiB", "Límite 256 MiB"],
    ["Memoria que agregó el proceso", "<b>57 a 62 MiB</b>", "<b>98 MiB</b>", "<b>155 MiB</b>"],
    ["Tiempo", "13 s", "10 s", "10 s"],
    ["Resultado frente a gdalwarp", "idéntico", "idéntico", "idéntico"],
], (0.40, 0.20, 0.20, 0.20)))
S.append(P("Tiles sintéticos, guardados por franjas con compresión LZW. Con JPEG hay pequeñas diferencias de redondeo y "
           "en los bordes semitransparentes.", "note"))
S.append(KeepTogether([P("Y nubes de puntos LiDAR", "h2"), P(
    "<b>florast.lidar_to_raster</b> resume los puntos LAS/LAZ por celda: altura máxima, mínima o media, conteo y "
    "densidad. Con 4 millones de puntos y un límite de 16 MiB usó <b>5,7 MiB</b>. El resultado coincide con PDAL, salvo "
    "los puntos que caen justo en la línea entre dos celdas. Usa 8 bytes de disco temporal por punto.")]))

# ---------------------------------------------------------------- 4. Frente a otras herramientas
S.append(PageBreak())
S.append(P("4  ·  FloRast frente a otras herramientas", "h1"))
S.append(P(
    "FloRast se comparó contra las herramientas que se usan hoy para el mismo trabajo: <b>GDAL + NumPy</b> (el "
    "script clásico en Python), <b>odc-stac</b> (una de las librerías de Python más usadas para cargar imágenes de "
    "catálogos STAC) y los <b>algoritmos nativos de QGIS</b>. Todas las cifras vienen de las pruebas del "
    "proyecto."))
S.append(P("Lo que ofrece cada una", "h2"))
cap = [
    ["", "FloRast", "GDAL + NumPy (script)", "odc-stac + xarray", "QGIS nativo"],
    ["Funciona sin GDAL", "<b>Sí</b>", "No", "No (usa rasterio, que usa GDAL)", "No"],
    ["Composición temporal desde un catálogo STAC en una sola llamada", "<b>Sí</b>",
     "No: buscar, recortar cada banda, apilar y calcular, en un script propio",
     "Carga en una llamada; la mediana se calcula aparte con xarray", "No, sin complementos"],
    ["Límite total de memoria fijado por el usuario", "<b>Sí</b>: imágenes, cálculo, polígonos y resultados",
     "No: solo la caché de GDAL", "No hay un límite total", "No: solo la caché de GDAL"],
    ["Protege al programa que lo usa (corre en otro proceso)", "<b>Sí</b> (modo aislado)",
     "Las herramientas de GDAL sí; los scripts, no", "No: corre dentro de tu programa", "No: corre dentro de QGIS"],
    ["Instalación", "<b>pip install florast</b>: un paquete de 8,5 MB, sin dependencias",
     "Bibliotecas de C (PROJ, libtiff, curl…) más NumPy", "pip con rasterio, xarray, dask y más paquetes",
     "Instalador de QGIS"],
]
ct = table(cap, (0.22, 0.20, 0.20, 0.20, 0.18))
ct.setStyle(TableStyle([("BACKGROUND", (1, 0), (1, 0), GREEN_D), ("BACKGROUND", (1, 1), (1, -1), GREEN_L)]))
S.append(ct)
S.append(Spacer(1, 3 * mm))
S.append(P("Composición temporal: mismo resultado, con una fracción de la memoria", "h2"))
S.append(table([
    ["Región mediana (9,7 Mpx, 92 escenas)", "FloRast", "GDAL + NumPy", "odc-stac"],
    ["Memoria", "<b>217,5 MiB reales</b> (límite 256 MiB)", "Más de 3 GB solo en arreglos (cálculo)", "Sin límite total"],
    ["Resultado", "<b>Referencia</b>", "Igual a FloRast (zona revisada: 260 901 de 260 902 píxeles)",
     "Máscara idéntica; 99,48 % de píxeles iguales"],
    ["Pasos para el usuario", "<b>1 llamada</b>", "Script propio de varios pasos", "Carga + cálculo con xarray"],
], (0.25, 0.25, 0.27, 0.23)))
S.append(P("La pequeña diferencia con odc-stac en la región mediana no está en FloRast: se rastreó a cómo "
           "odc-stac remuestrea algunas bandas, y ahí FloRast coincide con GDAL. En la región pequeña, las tres "
           "dan exactamente lo mismo.", "note"))
S.append(P("Estadísticas por polígono: hasta 23 veces más rápido, con el mismo resultado", "h2"))
S.append(table([
    ["2300 × 1700 px, 301 polígonos", "FloRast", "GDAL + NumPy", "QGIS nativo"],
    ["Tiempo", "<b>0,10 s</b> en Python · <b>0,14 s</b> dentro de QGIS", "2,3 s", "2,58 s"],
    ["Resultado", "<b>Referencia</b> (límite de 64 MiB)", "<b>301/301 idénticos</b>",
     "<b>294/294 válidos idénticos</b>; el único distinto es un polígono inválido"],
], (0.25, 0.27, 0.20, 0.28)))
S.append(Spacer(1, 2 * mm))
S.append(stats([("23×", "más rápido que GDAL + NumPy<br/>(estadísticas por polígono)"),
                ("18×", "más rápido que QGIS nativo<br/>(mismo caso, dentro de QGIS)"),
                ("6×", "más rápido que GDAL + NumPy<br/>con un ortomosaico de dron"),
                ("8×", "menos memoria que GDAL + NumPy<br/>con el ortomosaico de dron")]))
S.append(P("Tiempos de una corrida en el mismo equipo, con los archivos ya en disco: sirven como orientación. "
           "Dron: 1,4 s con un límite de 128 MB, frente a 8,4 s y cerca de 1 GB.", "note"))
S.append(P("Estabilidad: QGIS sigue respondiendo", "h2"))
S.append(table([
    ["Medido dentro de QGIS 4.4", "FloRast", "Criterio"],
    ["Atraso del mapa mientras calcula", "<b>3 ms</b> (igual que sin trabajo)", "menos de 100 ms"],
    ["Cancelar", "<b>37–60 ms</b>, sin archivos a medias", "menos de 1 s"],
    ["Matar a la fuerza el proceso de cálculo", "<b>QGIS sigue abierto</b> y el algoritmo vuelve a funcionar", "QGIS vivo"],
    ["12 ejecuciones seguidas", "<b>La memoria de QGIS no crece</b>", "sin crecimiento"],
], (0.36, 0.44, 0.20)))

# ---------------------------------------------------------------- 5. Para qué serviría
S.append(Spacer(1, 4 * mm))
S.append(P("5  ·  ¿Para qué serviría?", "h1"))
S.append(P("Para cualquier trabajo que combine <b>muchas imágenes en el tiempo</b> o <b>áreas grandes</b> en un "
           "computador común:"))
S.append(table([
    ["Quién", "Para qué", "Cómo, con FloRast"],
    ["Agricultura", "Vigor del cultivo de cada potrero durante el verano",
     "Mediana del NDVI recortada al predio y estadísticas por potrero"],
    ["Incendios", "Severidad de un incendio por comuna o por predio", "NBR antes y después; estadísticas por polígono"],
    ["Recursos hídricos", "Superficie con agua en embalses y humedales", "NDWI por mes; conteo de píxeles por polígono"],
    ["Forestal y conservación", "Seguimiento de la vegetación en áreas protegidas", "Composiciones por temporada y estadísticas por unidad"],
    ["Consultoras y municipios", "Informes por región sin servidores ni equipos caros", "El mismo flujo en un portátil, con memoria acotada"],
    ["Complementos de QGIS", "Cálculo pesado sin arriesgar la sesión del usuario", "Modo aislado: el motor corre en otro proceso"],
    ["Servidores y notebooks en la nube", "Procesar sin instalar GDAL", "pip install de un paquete sin dependencias de C"],
], (0.22, 0.38, 0.40)))
S.append(KeepTogether([P("Estadísticas por polígono, en un dibujo", "h2"), zonal_figure()]))
S.append(Spacer(1, 4 * mm))
ex = """import florast

# 1. NDVI mediano del verano, recortado al predio
florast.composite(aoi="predio.geojson",
                  datetime="2025-12-01T00:00:00Z/2026-02-28T23:59:59Z",
                  output="ndvi_verano.tif").result()

# 2. Estadísticas por potrero (CSV: media, mín., máx., desviación…)
florast.zonal_stats("ndvi_verano.tif", "potreros.geojson",
                    "ndvi_por_potrero.csv").result()"""
ex_t = Table([[P("Ejemplo completo: “NDVI de verano por potrero”", "cellh")], [Preformatted(ex, ss["code"])]], colWidths=[CW])
ex_t.setStyle(TableStyle([("BACKGROUND", (0, 0), (0, 0), GREEN_D), ("BACKGROUND", (0, 1), (0, 1), GREEN_L),
                          ("LEFTPADDING", (0, 0), (-1, -1), 8), ("TOPPADDING", (0, 0), (-1, -1), 5),
                          ("BOTTOMPADDING", (0, 0), (-1, -1), 6)]))
S.append(KeepTogether([ex_t, Spacer(1, 2 * mm), P(
    "En QGIS es lo mismo con dos algoritmos del Processing Toolbox: <b>FloRast → Composición temporal</b> (con la "
    "capa del predio como región) y <b>FloRast → Estadísticas zonales (memoria acotada)</b>, que entrega una copia "
    "de la capa de potreros con los campos _count, _sum, _mean, _min, _max y _stdev.", "note")]))

# ---------------------------------------------------------------- 5. Técnico: qué es cada uno + memoria
S.append(PageBreak())
S.append(P("6  ·  Comparación técnica con GDAL", "h1"))
S.append(P("6.1  Qué es cada uno", "h2"))
S.append(compare_table([
    ["", "GDAL", "FloRast"],
    ["Qué es", "Biblioteca general para leer, escribir y transformar datos geoespaciales",
     "Motor para un flujo concreto: STAC → COG en la nube → reproyección y mosaico → cálculo por bloques → COG, más polígonos"],
    ["Formatos ráster", "138 controladores (GDAL 3.13.3, medido en QGIS 4.4)", "Lee GeoTIFF/COG (Deflate, LZW, ZSTD, JPEG); escribe COG"],
    ["Formatos vectoriales", "Decenas (OGR): GeoPackage, shapefile, GeoJSON…", "GeoJSON (lon/lat o con código EPSG)"],
    ["Lenguaje", "C y C++, con muchas dependencias de C (PROJ, libtiff, curl…)", "Rust, sin dependencias de C obligatorias"],
    ["Madurez", "Décadas de uso; base de QGIS, ArcGIS, R y el Python geoespacial", "Versión 0.0.6, en desarrollo"],
    ["Composición temporal", "No como operación propia: se arma con NumPy, xarray o pasos manuales",
     "Integrada, por bloques: mediana, media, mín., máx., conteo, percentiles"],
]))
S.append(P("6.2  Memoria", "h2"))
S.append(compare_table([
    ["", "GDAL (+ NumPy)", "FloRast"],
    ["Qué se limita", "La caché de bloques de GDAL (GDAL_CACHEMAX): <b>395 MiB</b> por defecto en este equipo (medido)",
     "<b>Todo</b>: teselas, bloques intermedios, reproyección, salida, polígonos y resultados por polígono"],
    ["Arreglos del script", "Sin límite: los decide el script", "No hay arreglos completos: bloques de 512 × 512"],
    ["Si no alcanza", "Falla la reserva de memoria o el sistema mata el proceso",
     "Espera a que se libere memoria; si un bloque o la capa de polígonos no cabe, lo avisa <b>antes de empezar</b>"],
]))
S.append(Spacer(1, 3 * mm))
S.append(KeepTogether([
    P("<b>Ejemplo con números.</b> Región mediana del caso emblemático: 2 856 × 3 411 píxeles, 20 días con datos."),
    memory_chart(),
    P("La barra de GDAL + NumPy es un <b>cálculo</b> (20 arreglos float64 de 78 MB más la copia de np.stack). La de "
      "FloRast es el pico real medido.", "note"),
]))

# ---------------------------------------------------------------- 6. Estabilidad
S.append(P("6.3  Estabilidad dentro de QGIS", "h2"))
S.append(P("Las herramientas de GDAL del Processing Toolbox también corren como programas aparte. La diferencia "
           "está en los flujos de varios pasos y en los scripts de Python, que corren dentro de QGIS: ahí FloRast "
           "mantiene a QGIS protegido.", "note"))
S.append(Spacer(1, 3 * mm))
S.append(isolated_figure())
S.append(Spacer(1, 3 * mm))
S.append(table([
    ["Prueba en QGIS 4.4 (con el mapa moviéndose y clics simulados)", "Resultado", "Criterio"],
    ["Atraso del bucle de eventos (lo que se siente como “congelado”)", "p99 de <b>3,1 a 3,4 ms</b>, máximo 7,4 ms; sin trabajo: 3,2 ms", "p99 &lt; 100 ms"],
    ["Otro hilo de Python mientras el motor trabaja", "atraso p99 de <b>1,0 ms</b>", "sin demoras"],
    ["Cancelar desde Processing", "<b>37–60 ms</b>, sin archivos a medias", "&lt; 1 s"],
    ["Matar a la fuerza el proceso trabajador", "QGIS sigue, muestra un error claro y el algoritmo vuelve a funcionar", "QGIS vivo"],
    ["12 ejecuciones seguidas", "la memoria de QGIS no crece", "sin crecimiento"],
], (0.40, 0.42, 0.18)))

S.append(P("6.4  Exactitud: ¿da lo mismo que GDAL?", "h2"))
S.append(table([
    ["Comparación", "Resultado medido"],
    ["Reproyección zona 18 → 19 frente a gdalwarp exacto (4,2 Mpx)",
     "Máscara idéntica; bilineal y cúbico 99,99 % idénticos (diferencias de 1 DN por redondeo)"],
    ["Caso emblemático (756 × 689 px, 46 escenas) frente a GDAL + NumPy y frente a odc-stac", "<b>100 % idéntico bit a bit</b>"],
    ["Estadísticas por polígono (2300 × 1700 px, 301 polígonos) frente a GDAL + NumPy",
     "<b>301/301 idénticas</b> (polígonos en UTM y en lon/lat); error relativo ≤ 1,6·10<super>−14</super>"],
    ["Las mismas, frente al algoritmo nativo de QGIS",
     "<b>294/294 polígonos válidos idénticos</b>. El único distinto es un polígono autointersectado (inválido): ahí "
     "QGIS y GDAL difieren, y FloRast coincide con GDAL"],
    ["Recorte por polígono en una composición real", "Máscara idéntica a gdal_rasterize; píxeles de adentro idénticos a la versión sin recorte"],
    ["Media Región de O'Higgins (102 Mpx): zona ya comparada contra GDAL, recortada de la salida",
     "Máscara idéntica; <b>99,998 %</b> de píxeles idénticos (5 difieren en ≤ 0,00014 de NDVI)"],
    ["Ortomosaico de dron con JPEG frente a GDAL (154 millones de valores)",
     "92,5 % idénticos, 97,9 % con diferencia ≤ 1 (de 0 a 255); máxima 4. JPEG pierde información y cada "
     "decodificador redondea distinto"],
], (0.42, 0.58)))

# ---------------------------------------------------------------- 7. Cuándo usar
S.append(P("7  ·  Cuándo usar cada uno", "h1"))
when = [
    ["Necesito…", "Usar"],
    ["Convertir, recortar, reproyectar o comprimir un ráster suelto", "GDAL"],
    ["Formatos distintos de GeoTIFF/COG (HDF, NetCDF, JPEG2000, ECW, MrSID…)", "GDAL"],
    ["Mediana o mayoría por polígono, o polígonos en otros formatos fuera de QGIS", "GDAL / QGIS"],
    ["La herramienta más probada del ecosistema", "GDAL"],
    ["Composición temporal de muchas escenas Sentinel-2 de un catálogo STAC", "FloRast"],
    ["Áreas grandes en un equipo con poca RAM, sin partir el trabajo a mano", "FloRast"],
    ["Estadísticas por polígono sobre un ráster grande, con memoria acotada", "FloRast"],
    ["Un proceso pesado desde la consola o un complemento de QGIS sin arriesgar la sesión", "FloRast (modo aislado)"],
    ["Un entorno donde no se puede o no se quiere instalar GDAL", "FloRast"],
]
wt = table(when, (0.74, 0.26), first_col_bold=False)
st = []
for r in range(1, len(when)):
    v = when[r][1]
    g = v.startswith("GDAL")
    st.append(("BACKGROUND", (1, r), (1, r), BLUE_L if g else GREEN_L))
    c = "#5AA9E6" if g else "#4CC38A"
    wt._cellvalues[r][1] = P(f"<font color='{c}'><b>{v}</b></font>", "cell")
wt.setStyle(TableStyle(st))
S.append(wt)
S.append(Spacer(1, 3 * mm))
S.append(box([P("<b>Se complementan.</b> FloRast escribe el mismo formato (COG) que GDAL, y se comparó contra GDAL "
                "en cada paso para asegurar que el resultado es el mismo.", "box")]))
# ---------------------------------------------------------------- 8. Lo que todavía no hace
S.append(P("8  ·  Lo que todavía no hace", "h1"))
S.append(P("FloRast está en su versión 0.0.6 y se especializa en un trabajo. Hoy:", "body"))
S += bullets([
    "Lee GeoTIFF y COG; para otros formatos (HDF, NetCDF, JPEG2000, ECW…) o para convertir un archivo suelto, GDAL.",
    "Desde Python ofrece la composición temporal, las estadísticas por polígono (en GeoJSON), el mosaico y LiDAR a ráster; en QGIS, solo las dos primeras.",
    "El mosaico no iguala colores ni aplica máscaras internas de GeoTIFF. LiDAR no clasifica puntos ni rellena huecos, y se probó casi solo con nubes sintéticas.",
    "Con límites de memoria muy chicos es más lento a propósito: en la región mediana, con 256 MiB, tardó 21 min, "
    "contra 148 s de odc-stac sin límite de memoria. Con más memoria descarga menos y termina antes (64 s en vez de "
    "117 s en la zona de prueba).",
    "La búsqueda en catálogos está probada con Sentinel-2 L2A de Earth Search. Solo Windows de 64 bits.",
])
S.append(P("9  ·  Para saber más", "h1"))
S.append(table([
    ["Documento del repositorio", "Contenido"],
    ["README.es.md", "Instalación y primer uso (incluye polígonos)"],
    ["docs/FloRast_guia_de_uso.pdf", "Guía de uso de la librería de Python: todos los comandos, con ejemplos"],
    ["docs/FLORAST_Y_GDAL.md", "Este mismo contenido, en texto"],
    ["docs/DESIGN.md", "Diseño y decisiones (parte vectorial: §10 octies)"],
    ["docs/STABILITY.md", "Pruebas con resultados medidos"],
    ["docs/BENCHMARKS.md", "Mediciones de rendimiento"],
], (0.35, 0.65)))
S.append(Spacer(1, 3 * mm))
S.append(P("Autor: Felipe Flores Cuadra, fundador y desarrollador. Contacto, soporte y aportes voluntarios: "
           "felipe.ignacio.geo@gmail.com. Licencia MIT, la misma de GDAL.", "note"))

doc.build(S)
print("ok", OUT)
