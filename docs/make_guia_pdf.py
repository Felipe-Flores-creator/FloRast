# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Genera docs/FloRast_guia_de_uso.pdf a partir de docs/GUIA_DE_USO.md.

Uso: python docs/make_guia_pdf.py docs/FloRast_guia_de_uso.pdf  (necesita reportlab y las
fuentes Segoe UI y Consolas de Windows).

Entiende el subconjunto de Markdown que usa la guía: títulos (#, ##, ###), párrafos, listas
con "-" o "1.", tablas, bloques de código con ``` y, dentro del texto, **negrita**, *cursiva* y
`código`. El primer título y el párrafo que lo sigue van a la portada.
"""

import os
import re
import sys

from reportlab.lib import colors
from reportlab.lib.pagesizes import A4
from reportlab.lib.styles import ParagraphStyle
from reportlab.lib.units import mm
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont
from reportlab.platypus import (
    BaseDocTemplate,
    CondPageBreak,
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
SRC = os.path.join(os.path.dirname(os.path.abspath(__file__)), "GUIA_DE_USO.md")
F = r"C:\Windows\Fonts"
pdfmetrics.registerFont(TTFont("Segoe", F + r"\segoeui.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-B", F + r"\segoeuib.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-I", F + r"\segoeuii.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-SB", F + r"\seguisb.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-L", F + r"\segoeuil.ttf"))
pdfmetrics.registerFont(TTFont("Mono", F + r"\consola.ttf"))
pdfmetrics.registerFont(TTFont("Mono-B", F + r"\consolab.ttf"))
pdfmetrics.registerFontFamily("Segoe", normal="Segoe", bold="Segoe-B", italic="Segoe-I", boldItalic="Segoe-B")
pdfmetrics.registerFontFamily("Mono", normal="Mono", bold="Mono-B", italic="Mono", boldItalic="Mono-B")

# Paleta oscura: fondo negro, texto claro y los colores de la flor como acentos.
BG = colors.HexColor("#0B0E10")
INK = colors.HexColor("#E9EDF0")
MUTED = colors.HexColor("#9AA6AE")
GREEN = colors.HexColor("#4CC38A")
CODE_BG = colors.HexColor("#14191D")
RULE = colors.HexColor("#2C353B")
ROW = colors.HexColor("#161B1F")
# Un color por pétalo (verde, rojo, dorado, azul, morado, naranjo) y su versión oscura para fondos.
PETALS = [colors.HexColor(c) for c in ("#4CC38A", "#E5484D", "#F2B84B", "#5AA9E6", "#A78BFA", "#F28C4B")]
PETALS_D = [colors.HexColor(c) for c in ("#24734E", "#A8302F", "#9A6B12", "#2B6496", "#5E4BA8", "#A55420")]
CENTER = colors.HexColor("#FFF1C9")
ACCENT = [0]  # índice del color de la sección actual

W, H = A4
M = 20 * mm
CW = W - 2 * M

ss = {
    "body": ParagraphStyle("body", fontName="Segoe", fontSize=10, leading=14.5, textColor=INK, spaceAfter=6),
    "lead": ParagraphStyle("lead", fontName="Segoe-L", fontSize=12.5, leading=18, textColor=INK, spaceAfter=10),
    "h1": ParagraphStyle("h1", fontName="Segoe-SB", fontSize=18, leading=23, textColor=INK, spaceBefore=6,
                         spaceAfter=8, keepWithNext=1),
    "h2": ParagraphStyle("h2", fontName="Segoe-SB", fontSize=13, leading=17, textColor=GREEN, spaceBefore=10,
                         spaceAfter=5, keepWithNext=1),
    "h3": ParagraphStyle("h3", fontName="Segoe-SB", fontSize=10.8, leading=14, textColor=INK, spaceBefore=6,
                         spaceAfter=3, keepWithNext=1),
    "bullet": ParagraphStyle("bullet", fontName="Segoe", fontSize=10, leading=14.5, textColor=INK, leftIndent=14,
                             bulletIndent=3, spaceAfter=3),
    "cell": ParagraphStyle("cell", fontName="Segoe", fontSize=8.6, leading=11.4, textColor=INK),
    "cellh": ParagraphStyle("cellh", fontName="Segoe-B", fontSize=8.6, leading=11.4, textColor=colors.white),
    "code": ParagraphStyle("code", fontName="Mono", fontSize=7.9, leading=10.2, textColor=INK),
    "kicker": ParagraphStyle("kicker", fontName="Segoe-B", fontSize=8.5, leading=11, textColor=GREEN, spaceAfter=2),
    "note": ParagraphStyle("note", fontName="Segoe-I", fontSize=8.3, leading=11, textColor=MUTED, spaceAfter=6),
}


def inline(t):
    """Markdown en línea → marcado de reportlab."""
    t = t.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    parts = re.split(r"(`[^`]+`)", t)
    out = []
    for p in parts:
        if p.startswith("`") and p.endswith("`") and len(p) > 1:
            out.append(f"<font name='Mono' color='#9FE3C1'>{p[1:-1]}</font>")
        else:
            # Los enlaces a la web se pueden pulsar; los relativos quedan como texto.
            p = re.sub(r"\[([^\]]+)\]\((https?://[^)\s]+)\)", r"<link href='\2' color='#5AA9F0'>\1</link>", p)
            p = re.sub(r"\[([^\]]+)\]\([^)\s]+\)", r"\1", p)
            p = re.sub(r"\*\*(.+?)\*\*", r"<b>\1</b>", p)
            p = re.sub(r"(?<![\w*])\*(?!\s)(.+?)(?<!\s)\*(?![\w*])", r"<i>\1</i>", p)
            out.append(p)
    return "".join(out)


def P(t, s="body"):
    return Paragraph(inline(t), ss[s])


def code_block(text):
    t = Table([[Preformatted(text, ss["code"])]], colWidths=[CW])
    t.setStyle(TableStyle([
        ("BACKGROUND", (0, 0), (-1, -1), CODE_BG),
        ("LINEBEFORE", (0, 0), (0, -1), 2.5, PETALS[ACCENT[0]]),
        ("LEFTPADDING", (0, 0), (-1, -1), 9),
        ("RIGHTPADDING", (0, 0), (-1, -1), 6),
        ("TOPPADDING", (0, 0), (-1, -1), 6),
        ("BOTTOMPADDING", (0, 0), (-1, -1), 6),
    ]))
    return t


def md_table(rows):
    ncol = len(rows[0])

    def word_w(tok):
        # Las palabras entre comillas invertidas van en letra monoespaciada.
        if tok.startswith("`") or tok.endswith("`"):
            return pdfmetrics.stringWidth(tok.strip("`"), "Mono", 8.6)
        return pdfmetrics.stringWidth(tok.replace("**", ""), "Segoe-B", 8.6)

    # Ancho mínimo: la palabra más larga de la columna (nunca se corta una palabra).
    mins = [max(word_w(t) for r in rows for t in r[c].split() or [""]) + 12 for c in range(ncol)]
    # El resto se reparte según el largo del texto de cada columna.
    lens = [min(max(max(len(r[c]) for r in rows), 8), 70) for c in range(ncol)]
    extra = max(CW - sum(mins), 0)
    widths = [m + extra * n / sum(lens) for m, n in zip(mins, lens)]
    widths = [w * CW / sum(widths) for w in widths]
    data = []
    for r, row in enumerate(rows):
        data.append([Paragraph(inline(v), ss["cellh" if r == 0 else "cell"]) for v in row])
    t = Table(data, colWidths=widths, repeatRows=1)
    st = [
        ("BACKGROUND", (0, 0), (-1, 0), PETALS_D[ACCENT[0]]),
        ("VALIGN", (0, 0), (-1, -1), "TOP"),
        ("TOPPADDING", (0, 0), (-1, -1), 4),
        ("BOTTOMPADDING", (0, 0), (-1, -1), 4),
        ("LEFTPADDING", (0, 0), (-1, -1), 5),
        ("RIGHTPADDING", (0, 0), (-1, -1), 5),
        ("LINEBELOW", (0, 0), (-1, -1), 0.4, RULE),
    ]
    for r in range(2, len(rows), 2):
        st.append(("BACKGROUND", (0, r), (-1, r), ROW))
    t.setStyle(TableStyle(st))
    return t


def split_row(line):
    return [c.strip() for c in line.strip().strip("|").split("|")]


def parse(lines):
    """Devuelve (título, párrafos de portada, flowables del cuerpo)."""
    title, cover, body = None, [], []
    i = 0
    n = len(lines)
    section_started = False
    while i < n:
        ln = lines[i].rstrip("\n")
        s = ln.strip()
        if not s:
            i += 1
            continue
        if s.startswith("```"):
            buf = []
            i += 1
            while i < n and not lines[i].strip().startswith("```"):
                buf.append(lines[i].rstrip("\n"))
                i += 1
            i += 1
            body.append(code_block("\n".join(buf)))
            body.append(Spacer(1, 2 * mm))
            continue
        if s == "---" or s.startswith("**Español** |"):  # separador o selector de idioma
            i += 1
            continue
        if s.startswith("# "):
            title = s[2:]
            i += 1
            continue
        if s.startswith("## "):
            if section_started:
                body.append(CondPageBreak(110 * mm))
                body.append(Spacer(1, 4 * mm))
            if section_started:
                ACCENT[0] = (ACCENT[0] + 1) % 6
            section_started = True
            col = PETALS[ACCENT[0]].hexval()[2:]
            body.append(Paragraph(f"<font color='#{col}'>■</font>&nbsp;&nbsp;" + inline(s[3:]), ss["h1"]))
            i += 1
            continue
        if s.startswith("### "):
            body.append(CondPageBreak(40 * mm))
            col = PETALS[ACCENT[0]].hexval()[2:]
            body.append(Paragraph(f"<font color='#{col}'>{inline(s[4:])}</font>", ss["h2"]))
            i += 1
            continue
        if s.startswith("|"):
            rows = []
            while i < n and lines[i].strip().startswith("|"):
                r = split_row(lines[i])
                if not all(re.fullmatch(r":?-{3,}:?", c) for c in r):
                    rows.append(r)
                i += 1
            body.append(md_table(rows))
            body.append(Spacer(1, 3 * mm))
            continue
        m = re.match(r"^(\s*)(-|\d+\.)\s+(.*)$", ln)
        if m:
            while i < n:
                m = re.match(r"^(\s*)(-|\d+\.)\s+(.*)$", lines[i].rstrip("\n"))
                if not m:
                    break
                text = m.group(3)
                i += 1
                while i < n and lines[i].startswith("  ") and lines[i].strip() and \
                        not re.match(r"^\s*(-|\d+\.)\s+", lines[i]):
                    text += " " + lines[i].strip()
                    i += 1
                mark = "•" if m.group(2) == "-" else m.group(2)
                body.append(Paragraph(inline(text), ss["bullet"], bulletText=mark))
            body.append(Spacer(1, 2 * mm))
            continue
        # Párrafo: líneas seguidas hasta una vacía o un bloque.
        buf = [s]
        i += 1
        while i < n:
            nx = lines[i].strip()
            if not nx or nx.startswith(("#", "|", "```", "- ")) or nx == "---" or re.match(r"^\d+\.\s", nx):
                break
            buf.append(nx)
            i += 1
        text = " ".join(buf)
        if not section_started:
            cover.append(text)
        else:
            body.append(P(text))
    return title, cover, body


def paint_bg(c):
    c.setFillColor(BG)
    c.rect(0, 0, W, H, stroke=0, fill=1)


def color_strip(c, x, y, w, h):
    for k, col in enumerate(PETALS):
        c.setFillColor(col)
        c.rect(x + k * w / 6, y, w / 6, h, stroke=0, fill=1)


def flower(c, cx, cy, s):
    """Flor de píxeles: un color por pétalo."""
    import math
    for i in range(-11, 12):
        for j in range(-11, 12):
            r = math.hypot(i, j)
            if r <= 2.7:
                col = CENTER
            else:
                ang = math.degrees(math.atan2(j, i))
                k = round((ang - 90) / 60) % 6
                a = math.radians(90 + k * 60)
                along = i * math.cos(a) + j * math.sin(a)
                across = -i * math.sin(a) + j * math.cos(a)
                if ((along - 6.0) / 4.1) ** 2 + (across / 2.7) ** 2 > 1:
                    continue
                col = PETALS[k]
            c.setFillColor(col)
            c.rect(cx + i * s - s / 2 + 0.25 * s, cy + j * s - s / 2 + 0.25 * s, s * 0.8, s * 0.8, stroke=0, fill=1)


def on_page(c, doc):
    c.saveState()
    paint_bg(c)
    color_strip(c, M, H - 10 * mm, 24 * mm, 1.2 * mm)
    c.setStrokeColor(RULE)
    c.setLineWidth(0.5)
    c.line(M, 14 * mm, W - M, 14 * mm)
    c.setFont("Segoe", 7.5)
    c.setFillColor(MUTED)
    c.drawString(M, 10 * mm, "FloRast — guía de uso de la librería de Python")
    c.drawRightString(W - M, 10 * mm, f"{doc.page}")
    c.restoreState()


def on_cover(c, doc):
    c.saveState()
    paint_bg(c)
    c.setFillColor(colors.HexColor("#12171A"))
    c.rect(0, H - 118 * mm, W, 118 * mm, stroke=0, fill=1)
    color_strip(c, 0, H - 118 * mm, W, 1.6 * mm)
    flower(c, W - 30 * mm, H - 30 * mm, 1.05 * mm)
    # Ventana de terminal estilizada con una línea de Python
    tx, ty, tw, th = W - 116 * mm, H - 96 * mm, 72 * mm, 50 * mm
    c.setFillColor(colors.HexColor("#050708"))
    c.setStrokeColor(RULE)
    c.roundRect(tx, ty, tw, th, 3 * mm, stroke=1, fill=1)
    for k, col in enumerate(["#E06C5F", "#E0A526", "#6CC08B"]):
        c.setFillColor(colors.HexColor(col))
        c.circle(tx + 6 * mm + k * 4.5 * mm, ty + th - 5 * mm, 1.3 * mm, stroke=0, fill=1)
    c.setFont("Mono", 8.2)
    lines = [("#A8DCC0", ">>> import florast"), ("#FFFFFF", ">>> job = florast.composite("),
             ("#FFFFFF", "...     aoi=\"predio.geojson\","), ("#FFFFFF", "...     datetime=\"2026-01…\","),
             ("#FFFFFF", "...     output=\"ndvi.tif\")"), ("#FFFFFF", ">>> job.result()"),
             ("#E0A526", "{'path': 'ndvi.tif', …}")]
    for k, (col, t) in enumerate(lines):
        c.setFillColor(colors.HexColor(col))
        c.drawString(tx + 5 * mm, ty + th - 13 * mm - k * 4.6 * mm, t)
    c.setFillColor(colors.white)
    c.setFont("Segoe-SB", 40)
    c.drawString(M, H - 52 * mm, "FloRast")
    c.setFont("Segoe-L", 17)
    c.drawString(M, H - 66 * mm, "Guía de uso de la")
    c.drawString(M, H - 75 * mm, "librería de Python")
    c.setFont("Segoe-SB", 11)
    c.drawString(M, H - 92 * mm, "Felipe Flores  ·  fundador y desarrollador")
    c.setFont("Segoe", 9.5)
    c.drawString(M, H - 104 * mm, "Todos los comandos, con ejemplos  ·  versión 0.0.7  ·  27 de diciembre de 2026")
    c.restoreState()


with open(SRC, encoding="utf-8") as f:
    title, cover, body = parse(f.readlines())

doc = BaseDocTemplate(OUT, pagesize=A4, leftMargin=M, rightMargin=M, topMargin=18 * mm, bottomMargin=20 * mm,
                      title="FloRast: guía de uso de la librería de Python", author="Felipe Flores",
                      subject="Todos los comandos de FloRast en Python, con ejemplos")
doc.addPageTemplates([
    PageTemplate(id="Cover", frames=[Frame(M, 20 * mm, CW, H - 118 * mm - 30 * mm, id="cover")], onPage=on_cover),
    PageTemplate(id="Body", frames=[Frame(M, 20 * mm, CW, H - 38 * mm, id="body")], onPage=on_page),
])

S = [Spacer(1, 6 * mm), Paragraph("PARA QUIÉN ES", ss["kicker"])]
S.append(P(cover[0], "lead"))
for t in cover[1:]:
    S.append(P(t, "note"))
S.append(Spacer(1, 4 * mm))
toc = [["Sección", "Contenido"],
       ["1. Antes de empezar", "Qué se necesita, instalación con pip y dónde escribir los comandos"],
       ["2. La idea clave", "Cada comando devuelve un trabajo: resultado, avance y cancelación"],
       ["3. Primer ejemplo completo", "NDVI de verano por potrero, de principio a fin"],
       ["4. Todos los comandos", "composite, zonal_stats, mosaic, lidar_to_raster, Engine, Job, modo aislado y errores"],
       ["5. Recetas", "Diez ejemplos listos para copiar"],
       ["6 a 8", "Formatos, lo que todavía no hace, licencia y contacto"]]
ACCENT[0] = 0  # la tabla de la portada va en verde
S.append(md_table(toc))
S.append(NextPageTemplate("Body"))
S.append(PageBreak())
S += body
doc.build(S)
print("ok", OUT)
