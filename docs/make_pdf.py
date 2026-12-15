"""Genera docs/FloRast_y_GDAL.pdf (explicativo, en español).

Uso: python docs/make_pdf.py docs/FloRast_y_GDAL.pdf  (necesita reportlab y las fuentes
Segoe UI y Consolas de Windows).
"""

import sys

from reportlab.graphics.shapes import Drawing, Line, Polygon, Rect, String
from reportlab.lib import colors
from reportlab.lib.enums import TA_CENTER, TA_LEFT
from reportlab.lib.pagesizes import A4
from reportlab.lib.styles import ParagraphStyle
from reportlab.lib.units import mm
from reportlab.pdfbase import pdfmetrics
from reportlab.pdfbase.ttfonts import TTFont
from reportlab.platypus import (
    BaseDocTemplate,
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
F = r"C:\Windows\Fonts"
pdfmetrics.registerFont(TTFont("Segoe", F + r"\segoeui.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-B", F + r"\segoeuib.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-I", F + r"\segoeuii.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-SB", F + r"\seguisb.ttf"))
pdfmetrics.registerFont(TTFont("Segoe-L", F + r"\segoeuil.ttf"))
pdfmetrics.registerFont(TTFont("Mono", F + r"\consola.ttf"))
pdfmetrics.registerFontFamily("Segoe", normal="Segoe", bold="Segoe-B", italic="Segoe-I", boldItalic="Segoe-B")

# Paleta
INK = colors.HexColor("#1F2A30")
MUTED = colors.HexColor("#5B6770")
GREEN = colors.HexColor("#2E7D5B")      # FloRast
GREEN_L = colors.HexColor("#E6F2EC")
BLUE = colors.HexColor("#3A6EA5")       # GDAL
BLUE_L = colors.HexColor("#E8EFF7")
AMBER = colors.HexColor("#B7791F")
AMBER_L = colors.HexColor("#FBF3E4")
RULE = colors.HexColor("#D5DBDF")
ROW = colors.HexColor("#F6F8F9")

W, H = A4
M = 20 * mm
CW = W - 2 * M

ss = {}
ss["body"] = ParagraphStyle("body", fontName="Segoe", fontSize=10, leading=14.5, textColor=INK, spaceAfter=6)
ss["lead"] = ParagraphStyle("lead", parent=ss["body"], fontName="Segoe-L", fontSize=12.5, leading=18, spaceAfter=10)
ss["h1"] = ParagraphStyle("h1", fontName="Segoe-SB", fontSize=19, leading=24, textColor=INK, spaceBefore=16, spaceAfter=8)
ss["h2"] = ParagraphStyle("h2", fontName="Segoe-SB", fontSize=13, leading=17, textColor=GREEN, spaceBefore=10, spaceAfter=5)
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


def table(rows, widths, head_color=INK, first_col_bold=True):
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
        ("BACKGROUND", (1, 0), (1, 0), BLUE),
        ("BACKGROUND", (2, 0), (2, 0), GREEN),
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
        d.add(Rect(x, y, bw, bh, rx=4, ry=4, fillColor=GREEN, strokeColor=None))
        lines = t.split("\n")
        for k, ln in enumerate(lines):
            yy = y + bh / 2 + (len(lines) - 1) * 5 - k * 10 - 3
            d.add(String(x + bw / 2, yy, ln, fontName="Segoe-SB", fontSize=8.4, fillColor=colors.white, textAnchor="middle"))
        for k, ln in enumerate(sub.split("\n")):
            d.add(String(x + bw / 2, y - 12 - k * 9.5, ln, fontName="Segoe", fontSize=7.2, fillColor=MUTED, textAnchor="middle"))
        if i < n - 1:
            ax = x + bw + 1
            d.add(Polygon([ax, y + bh / 2 + 4, ax + gap - 2, y + bh / 2, ax, y + bh / 2 - 4], fillColor=GREEN, strokeColor=None))
    # Banda inferior: lo que corre en todo el flujo
    d.add(Rect(0, 4, CW, 22, rx=3, ry=3, fillColor=AMBER_L, strokeColor=None))
    d.add(String(CW / 2, 12, "Todo por bloques de 512 × 512 px  ·  un solo límite de memoria  ·  cancelable en milisegundos  ·  fuera del hilo de QGIS",
                 fontName="Segoe-SB", fontSize=8, fillColor=AMBER, textAnchor="middle"))
    d.add(String(0, y + bh + 10, "UNA SOLA LLAMADA", fontName="Segoe-B", fontSize=7.5, fillColor=GREEN))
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
    d.add(String(x0, 140, "FloRast: un pedazo a la vez", fontName="Segoe-SB", fontSize=9.5, fillColor=GREEN))
    for i in range(6):
        for j in range(4):
            done = (j * 6 + i) < 14
            d.add(Rect(x0 + i * 24, 50 + j * 18, 21, 15, fillColor=GREEN if done else ROW,
                       strokeColor=RULE, strokeWidth=0.4))
    d.add(String(x0 + 72, 40, "imagen: bloques de 512 × 512 px", fontName="Segoe", fontSize=7.2, fillColor=MUTED, textAnchor="middle"))
    bx = x0 + 160
    d.add(Rect(bx, 50, half - 160, 54, fillColor=AMBER_L, strokeColor=AMBER, strokeWidth=0.8))
    d.add(String(bx + (half - 160) / 2, 108, "límite fijo (p. ej. 256 MB)", fontName="Segoe", fontSize=7.2, fillColor=AMBER, textAnchor="middle"))
    for k in range(3):
        d.add(Rect(bx + 8 + k * 22, 62, 18, 15, fillColor=GREEN, strokeColor=None))
    d.add(String(x0 + half / 2 - 8, 8, "La memoria no depende del área: solo cambia el tiempo",
                 fontName="Segoe-I", fontSize=7.6, fillColor=MUTED, textAnchor="middle"))
    return d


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



def on_page(c, doc):
    c.saveState()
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
    c.setFillColor(GREEN)
    c.rect(0, H - 118 * mm, W, 118 * mm, stroke=0, fill=1)
    # Grilla decorativa (bloques)
    c.setStrokeColor(colors.HexColor("#3F9670"))
    c.setLineWidth(0.6)
    s = 9 * mm
    x0 = W - 82 * mm
    for i in range(9):
        for j in range(8):
            shade = (i * 7 + j * 3) % 5
            c.setFillColor(colors.HexColor(["#2E7D5B", "#358A65", "#3F9670", "#4AA37B", "#5BB089"][shade]))
            c.rect(x0 + i * s, H - 112 * mm + j * s, s - 1.2, s - 1.2, stroke=0, fill=1)
    c.setFillColor(colors.white)
    c.setFont("Segoe-SB", 40)
    c.drawString(M, H - 52 * mm, "FloRast")
    c.setFont("Segoe-L", 17)
    c.drawString(M, H - 66 * mm, "Qué es, por qué conviene")
    c.drawString(M, H - 75 * mm, "y para qué sirve (frente a GDAL)")
    c.setFont("Segoe", 9.5)
    c.drawString(M, H - 100 * mm, "Documento explicativo  ·  versión 0.0.1  ·  15 de diciembre de 2026")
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
    "<b>No reemplaza a GDAL en todo.</b> GDAL lee 138 formatos y lleva décadas de uso. FloRast cubre un "
    "trabajo concreto, el de muchas imágenes y áreas grandes, y lo hace con memoria acotada. Su resultado "
    "es un GeoTIFF normal (COG) que GDAL, QGIS o ArcGIS abren como cualquier otro ráster.", "box")]))
S.append(Spacer(1, 5 * mm))
S.append(P(
    "Todo lo que este documento presenta como <b>medido</b> viene de pruebas reales del proyecto (detalle en "
    "docs/STABILITY.md). Lo que es <b>cálculo</b> o diseño se dice explícitamente. Equipo de las mediciones: "
    "Windows 11, Intel i5-1240P, 7,7 GB de RAM, QGIS 4.4.0 con GDAL 3.13.3.", "note"))
S.append(NextPageTemplate("Body"))
S.append(PageBreak())

# ---------------------------------------------------------------- 1. Palabras simples
S.append(P("1  ·  FloRast en palabras simples", "h1"))
S.append(P(
    "Una imagen satelital es como un libro enorme. La forma habitual de procesarla es <b>fotocopiar el libro "
    "entero</b> sobre la mesa y después trabajar: si el libro no cabe en la mesa, todo se cae (el programa se "
    "cierra o el computador se pone muy lento). FloRast lee <b>una página a la vez</b>: la procesa, guarda el "
    "resultado y la suelta. Antes de empezar, el usuario dice cuánta mesa hay, por ejemplo 256 MB, y FloRast "
    "<b>nunca usa más que eso</b>, sea la imagen chica o del tamaño de una región entera."))
S.append(Spacer(1, 2 * mm))
S.append(books())
S.append(Spacer(1, 3 * mm))
S.append(P("Qué hace hoy, paso a paso", "h2"))
S += bullets([
    "<b>Busca</b> imágenes Sentinel-2 en un catálogo de internet (STAC) por región y fechas.",
    "<b>Lee de la nube solo los pedazos</b> que necesita, sin descargar escenas completas.",
    "<b>Junta</b> las imágenes en una misma grilla, aunque vengan de zonas UTM distintas.",
    "<b>Calcula un índice</b> (NDVI, NDWI, NBR, EVI), <b>quita las nubes</b> y lo <b>resume en el tiempo</b> "
    "(por ejemplo, la mediana del verano).",
    "<b>Recorta con un polígono</b>: un predio, una comuna, una cuenca. <i>(Nuevo.)</i>",
    "<b>Calcula estadísticas por polígono</b>: media, mínimo, máximo, desviación… del NDVI de cada potrero. <i>(Nuevo.)</i>",
])
S.append(Spacer(1, 2 * mm))
S.append(pipeline())

# ---------------------------------------------------------------- 2. En qué es mejor
S.append(PageBreak())
S.append(P("2  ·  ¿En qué es mejor?", "h1"))
S.append(P("No es mejor que GDAL en todo (ver la sección 4). Es mejor en <b>seis aspectos concretos</b>, y cada uno "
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
    "<b>Velocidad, con cautela.</b> En el caso de prueba de estadísticas por polígono (2300 × 1700 px, 301 "
    "polígonos, límite de 64 MiB), FloRast tardó <b>0,14 s</b> dentro de QGIS y el algoritmo nativo de QGIS "
    "<b>2,58 s</b>. Es una sola corrida y sirve como orientación: la comparación formal de velocidad es de la "
    "etapa final del proyecto.", "box")], bg=AMBER_L, edge=AMBER))

# ---------------------------------------------------------------- 3. Para qué serviría
S.append(PageBreak())
S.append(P("3  ·  ¿Para qué serviría?", "h1"))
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
ex_t.setStyle(TableStyle([("BACKGROUND", (0, 0), (0, 0), GREEN), ("BACKGROUND", (0, 1), (0, 1), GREEN_L),
                          ("LEFTPADDING", (0, 0), (-1, -1), 8), ("TOPPADDING", (0, 0), (-1, -1), 5),
                          ("BOTTOMPADDING", (0, 0), (-1, -1), 6)]))
S.append(KeepTogether([ex_t, Spacer(1, 2 * mm), P(
    "En QGIS es lo mismo con dos algoritmos del Processing Toolbox: <b>FloRast → Composición temporal</b> (con la "
    "capa del predio como región) y <b>FloRast → Estadísticas zonales (memoria acotada)</b>, que entrega una copia "
    "de la capa de potreros con los campos _count, _sum, _mean, _min, _max y _stdev.", "note")]))

# ---------------------------------------------------------------- 4. Cuándo no
S.append(P("4  ·  Cuándo no conviene (todavía)", "h1"))
S += bullets([
    "Para formatos distintos de GeoTIFF/COG (HDF, NetCDF, JPEG2000, ECW…), o para convertir, recortar o reproyectar "
    "un archivo suelto: <b>GDAL</b>.",
    "Polígonos solo en GeoJSON (en QGIS se convierte solo). No hay mediana ni percentiles por polígono: exigen "
    "guardar todos los valores de cada zona, sin límite de memoria.",
    "La búsqueda en catálogos está probada solo con Sentinel-2 L2A de Earth Search.",
    "Desde Python y QGIS solo están la composición y las estadísticas por polígono; otras operaciones (pendiente, "
    "reclasificación, álgebra sobre rásters locales) existen solo en la API de Rust.",
    "Con un límite de memoria muy chico es lento a propósito: espera a que se libere memoria.",
    "Solo probado en Windows y todavía sin paquetes publicados.",
])

# ---------------------------------------------------------------- 5. Técnico: qué es cada uno + memoria
S.append(PageBreak())
S.append(P("5  ·  Comparación técnica con GDAL", "h1"))
S.append(P("5.1  Qué es cada uno", "h2"))
S.append(compare_table([
    ["", "GDAL", "FloRast"],
    ["Qué es", "Biblioteca general para leer, escribir y transformar datos geoespaciales",
     "Motor para un flujo concreto: STAC → COG en la nube → reproyección y mosaico → cálculo por bloques → COG, más polígonos"],
    ["Formatos ráster", "138 controladores (GDAL 3.13.3, medido en QGIS 4.4)", "Lee GeoTIFF/COG (Deflate, LZW, ZSTD); escribe COG"],
    ["Formatos vectoriales", "Decenas (OGR): GeoPackage, shapefile, GeoJSON…", "GeoJSON (lon/lat o con código EPSG)"],
    ["Lenguaje", "C y C++, con muchas dependencias de C (PROJ, libtiff, curl…)", "Rust, sin dependencias de C obligatorias"],
    ["Madurez", "Décadas de uso; base de QGIS, ArcGIS, R y el Python geoespacial", "Versión 0.0.1, en desarrollo"],
    ["Composición temporal", "No como operación propia: se arma con NumPy, xarray o pasos manuales",
     "Integrada, por bloques: mediana, media, mín., máx., conteo, percentiles"],
]))
S.append(P("5.2  Memoria", "h2"))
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
S.append(PageBreak())
S.append(P("5.3  Estabilidad dentro de QGIS", "h2"))
S.append(box([P(
    "<b>Para ser justos con GDAL:</b> las herramientas de GDAL del Processing Toolbox ya corren en un proceso "
    "separado (gdalwarp, gdal_translate… como programas externos). Si una se cae, QGIS sigue funcionando. Las "
    "diferencias aparecen en los flujos de varios pasos y en los scripts de Python, que corren dentro de QGIS.",
    "box")], bg=BLUE_L, edge=BLUE))
S.append(Spacer(1, 3 * mm))
S.append(table([
    ["Prueba en QGIS 4.4 (con el mapa moviéndose y clics simulados)", "Resultado", "Criterio"],
    ["Atraso del bucle de eventos (lo que se siente como “congelado”)", "p99 de <b>3,1 a 3,4 ms</b>, máximo 7,4 ms; sin trabajo: 3,2 ms", "p99 &lt; 100 ms"],
    ["Otro hilo de Python mientras el motor trabaja", "atraso p99 de <b>1,0 ms</b>", "sin demoras"],
    ["Cancelar desde Processing", "<b>37–60 ms</b>, sin archivos a medias", "&lt; 1 s"],
    ["Matar a la fuerza el proceso trabajador", "QGIS sigue, muestra un error claro y el algoritmo vuelve a funcionar", "QGIS vivo"],
    ["12 ejecuciones seguidas", "la memoria de QGIS no crece", "sin crecimiento"],
], (0.40, 0.42, 0.18)))

S.append(P("5.4  Exactitud: ¿da lo mismo que GDAL?", "h2"))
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
], (0.42, 0.58)))

# ---------------------------------------------------------------- 7. Cuándo usar
S.append(PageBreak())
S.append(P("6  ·  Cuándo usar cada uno", "h1"))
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
    c = "#3A6EA5" if g else "#2E7D5B"
    wt._cellvalues[r][1] = P(f"<font color='{c}'><b>{v}</b></font>", "cell")
wt.setStyle(TableStyle(st))
S.append(wt)
S.append(Spacer(1, 3 * mm))
S.append(box([P("<b>Se complementan.</b> FloRast escribe el mismo formato (COG) que GDAL, y se comparó contra GDAL "
                "en cada paso para asegurar que el resultado es el mismo.", "box")]))
S.append(P("7  ·  Para saber más", "h1"))
S.append(table([
    ["Documento del repositorio", "Contenido"],
    ["README.md", "Instalación y primer uso (incluye polígonos)"],
    ["docs/FLORAST_Y_GDAL.md", "Este mismo contenido, en texto"],
    ["docs/DESIGN.md", "Diseño y decisiones (parte vectorial: §10 octies)"],
    ["docs/STABILITY.md", "Pruebas con resultados medidos"],
    ["docs/BENCHMARKS.md", "Mediciones de rendimiento"],
], (0.35, 0.65)))
S.append(Spacer(1, 3 * mm))
S.append(P("Repositorio: github.com/Felipe-Flores-creator/FloRast", "note"))

doc.build(S)
print("ok", OUT)
