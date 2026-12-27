# SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
# SPDX-License-Identifier: MIT
"""Panel de etiquetado: dibujar en el navegador las etiquetas con que se entrena.

:func:`label_segmentation` abre el panel para dibujar polígonos y
:func:`label_detection` para dibujar cajas. Los dos guardan un GeoJSON en el
sistema de coordenadas de la imagen, listo para ``train_segmenter`` y
``train_detector``.

La imagen se lee por partes (sirven mosaicos y escenas satelitales grandes) y
nada sale del equipo: el panel lo atiende un servidor propio que solo escucha
en ``127.0.0.1`` y pide una clave distinta en cada sesión.
"""

import json
import math
import os
import re
import secrets
import shutil
import threading
import webbrowser
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

from ._florast import InvalidInputError, RasterView, UnsupportedError

#: Mayor envío que se acepta del navegador.
_MAX_BODY = 512 << 20
#: Teselas que se calculan a la vez.
_TILE_JOBS = 4


def _text(v):
    """El valor de un atributo como texto, igual que lo lee el entrenamiento."""
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, (str, int, float)):
        return str(v)
    return None


def _file_epsg(doc, what):
    """EPSG de las coordenadas de un GeoJSON (sin ``crs``, longitud/latitud)."""
    crs = doc.get("crs")
    if crs is None:
        return 4326
    name = str((crs.get("properties") or {}).get("name", "")).upper()
    if name.endswith("CRS84"):
        return 4326
    m = re.search(r"EPSG.*?(\d+)$", name)
    if not m:
        raise UnsupportedError(f"{what}: el sistema de coordenadas '{name}' no tiene código EPSG")
    return int(m.group(1))


def _polygons(geometry, what):
    """Polígonos de una geometría: lista de listas de anillos."""
    kind = geometry.get("type")
    if kind == "Polygon":
        return [geometry["coordinates"]]
    if kind == "MultiPolygon":
        return list(geometry["coordinates"])
    if kind == "GeometryCollection":
        return [p for g in geometry["geometries"] for p in _polygons(g, what)]
    raise InvalidInputError(f"{what}: solo se aceptan polígonos, y hay un {kind}")


class LabelSession:
    """Un panel de etiquetado abierto. Se crea con :func:`label_segmentation`
    o :func:`label_detection`."""

    def __init__(self, mode, raster, output, classes, class_property, bands, engine,
                 open_browser, port):
        raster = os.fspath(raster)
        remote = "://" in raster
        if output is None:
            if remote:
                raise InvalidInputError("con una imagen de internet, indique 'output'")
            output = os.path.splitext(raster)[0] + "_etiquetas.geojson"
        #: Ruta del GeoJSON.
        self.output = os.path.abspath(os.fspath(output))
        if not os.path.isdir(os.path.dirname(self.output)):
            raise InvalidInputError(f"no existe la carpeta de '{self.output}'")
        if not self.output.lower().endswith((".geojson", ".json")):
            raise InvalidInputError("'output' debe terminar en .geojson (o .json)")
        if isinstance(classes, str):
            classes = [classes]
        classes = [str(c).strip() for c in classes or []]
        if "" in classes or len(set(classes)) != len(classes):
            raise InvalidInputError("hay clases vacías o repetidas")
        if not class_property:
            raise InvalidInputError("'class_property' no puede estar vacío")
        self.class_property = class_property

        self._view = RasterView(raster, engine)
        if self._view.epsg is None:
            raise UnsupportedError(
                f"'{raster}' no declara su sistema de coordenadas (código EPSG), y sin él las "
                "etiquetas no se pueden ubicar al entrenar. Asígnelo, por ejemplo, con "
                "`gdal_edit.py -a_srs EPSG:32719 imagen.tif`.")
        n, alpha = self._view.bands, self._view.alpha
        if bands is None:
            colors = n - (1 if alpha else 0)
            bands = (1, 2, 3) if colors >= 3 else (1, 1, 1)
        bands = [bands] * 3 if isinstance(bands, int) else [int(b) for b in bands]
        if len(bands) != 3 or not all(1 <= b <= n for b in bands):
            raise InvalidInputError(f"'bands' son tres bandas entre 1 y {n}")

        self._lock = threading.Lock()
        self._finished = threading.Event()
        self._error = None
        self._client = 0  # la última pestaña abierta: es la única que guarda
        self._rev = 0
        self._props = []  # atributos de los elementos que ya venían en el archivo
        self._without_area = []  # elementos sin geometría: se conservan tal cual
        self._shapes = []
        self._existed = os.path.exists(self.output)
        if self._existed:
            self._load()
        seen = [s["cls"] for s in self._shapes]
        self._classes = list(dict.fromkeys(classes + sorted(set(seen)))) or ["objeto"]
        self._info = {
            "mode": mode,
            "name": raster.replace("\\", "/").rsplit("/", 1)[-1],
            "output": self.output,
            "size": self._view.size,
            "bands": n,
            "show": bands,
            "ranges": [_finite(r) for r in self._view.ranges()],
            "u8": self._view.is_u8,
            "maxZoom": self._view.max_zoom,
            "transform": self._view.transform,
            "epsg": self._view.epsg,
        }

        self._token = secrets.token_urlsafe(16)
        self._tiles = threading.BoundedSemaphore(_TILE_JOBS)
        self._server = _Server(("127.0.0.1", port), _Handler)
        self._server.session = self
        self._thread = threading.Thread(target=self._server.serve_forever,
                                        name="florast-label", daemon=True)
        self._thread.start()
        #: Dirección del panel, solo válida en este equipo y en esta sesión.
        self.url = f"http://127.0.0.1:{self._server.server_address[1]}/{self._token}/"
        if open_browser:
            webbrowser.open(self.url)

    # --- archivo ---------------------------------------------------------

    def _load(self):
        """Lee el GeoJSON que ya existe y lo lleva a píxeles de la imagen."""
        what = f"'{self.output}'"
        try:
            with open(self.output, encoding="utf-8-sig") as f:
                doc = json.load(f)
            features = [doc] if doc["type"] == "Feature" else doc["features"]
            epsg = _file_epsg(doc, what)
            points, found = [], []
            for i, ft in enumerate(features):
                if ft.get("geometry") is None:
                    self._without_area.append(ft)
                    continue
                props = ft.get("properties") or {}
                cls = _text(props.get(self.class_property))
                if cls is None:
                    raise InvalidInputError(
                        f"{what}: el elemento {i} no tiene el atributo de clase "
                        f"'{self.class_property}'. Sus atributos: {', '.join(props) or 'ninguno'}. "
                        "Elija uno con 'class_property'.")
                parts = []
                for polygon in _polygons(ft["geometry"], what):
                    rings = []
                    for ring in polygon:
                        ring = [(float(p[0]), float(p[1])) for p in ring]
                        if len(ring) > 1 and ring[0] == ring[-1]:
                            ring.pop()
                        if len(ring) >= 3:
                            rings.append((len(points), len(ring)))
                            points += ring
                    if rings:
                        parts.append(rings)
                if not parts:
                    self._without_area.append(ft)
                    continue
                found.append((ft, cls, parts))
        except (ValueError, KeyError, TypeError, IndexError, AttributeError) as e:
            raise InvalidInputError(f"{what} no es un GeoJSON de polígonos válido: {e}") from e
        if epsg != self._view.epsg:
            points = self._view.project(points, epsg)
        if not all(math.isfinite(x) and math.isfinite(y) for x, y in points):
            raise InvalidInputError(f"{what}: hay puntos que no se pueden llevar a la imagen")
        x0, a, b, y0, d, e = self._view.transform
        det = a * e - b * d
        px = [[(e * (x - x0) - b * (y - y0)) / det, (a * (y - y0) - d * (x - x0)) / det]
              for x, y in points]
        for ft, cls, parts in found:
            self._shapes.append({
                "cls": cls, "src": len(self._props),
                "parts": [[px[at:at + n] for at, n in rings] for rings in parts],
            })
            self._props.append({k: v for k, v in ft.items() if k not in ("type", "geometry")})

    def _feature(self, shape):
        x0, a, b, y0, d, e = self._view.transform
        parts = []
        for rings in shape["parts"]:
            out = [[[x0 + c * a + r * b, y0 + c * d + r * e] for c, r in ring] for ring in rings]
            parts.append([ring + [ring[0]] for ring in out])
        one = len(parts) == 1
        base = self._props[shape["src"]] if shape["src"] is not None else {}
        props = dict(base.get("properties") or {})
        if _text(props.get(self.class_property)) != shape["cls"]:
            props[self.class_property] = shape["cls"]
        return {**base, "type": "Feature", "properties": props,
                "geometry": {"type": "Polygon" if one else "MultiPolygon",
                             "coordinates": parts[0] if one else parts}}

    def _write(self):
        """Escribe el GeoJSON completo y recién entonces reemplaza el anterior."""
        doc = {
            "type": "FeatureCollection",
            "crs": {"type": "name",
                    "properties": {"name": f"urn:ogc:def:crs:EPSG::{self._view.epsg}"}},
            "features": [self._feature(s) for s in self._shapes],
        }
        if self._without_area:
            doc["features"] += self._without_area
        tmp = self.output + ".tmp"
        try:
            with open(tmp, "w", encoding="utf-8", newline="\n") as f:
                json.dump(doc, f, ensure_ascii=False, allow_nan=False)
            backup = self.output + ".bak"
            if self._existed and not os.path.exists(backup):
                shutil.copy2(self.output, backup)
            os.replace(tmp, self.output)
        finally:
            if os.path.exists(tmp):
                os.remove(tmp)

    # --- lo que pide el navegador ------------------------------------------

    def _state(self):
        with self._lock:
            self._client += 1
            self._rev = 0
            return {**self._info, "client": self._client, "classes": self._classes,
                    "shapes": self._shapes}

    def _save(self, body, finish):
        """Guarda lo que manda la pestaña ``client``. Devuelve un mensaje si no
        corresponde guardarlo."""
        shapes = [_check_shape(s, len(self._props)) for s in body["shapes"]]
        classes = [str(c) for c in body["classes"]]
        with self._lock:
            if self._finished.is_set():
                return "Esta sesión de etiquetado ya terminó."
            if body["client"] != self._client:
                return "El panel se abrió en otra pestaña: siga en esa."
            if body["rev"] > self._rev:  # si no, llegó tarde un guardado viejo
                changed = shapes != self._shapes
                self._classes, before, self._shapes = classes, self._shapes, shapes
                if changed or (finish and not os.path.exists(self.output)):
                    try:
                        self._write()
                    except BaseException:
                        self._shapes = before
                        raise
                self._rev = body["rev"]
            if finish:
                self._finished.set()
        return None

    def _tile(self, q):
        one = {k: v[0] for k, v in q.items()}
        bands = [int(v) for v in one["b"].split(",")]
        r = [float(v) for v in one["r"].split(",")]
        with self._tiles:
            return self._view.tile(int(one["z"]), int(one["x"]), int(one["y"]),
                                   bands, list(zip(r[::2], r[1::2])))

    # --- lo que usa quien llama ----------------------------------------------

    @property
    def done(self):
        """``True`` cuando se pulsó «Terminar» o se llamó a :meth:`close`."""
        return self._finished.is_set()

    def wait(self, timeout=None):
        """Espera a que se pulse «Terminar». ``False`` si se acabó el tiempo."""
        if timeout is not None:
            return self._finished.wait(timeout)
        while not self._finished.wait(0.5):  # por partes, para que Ctrl+C funcione
            pass
        return True

    def result(self):
        """Espera a que se pulse «Terminar», cierra el panel y resume lo
        etiquetado: ``output``, ``class_property``, ``objects`` y ``classes``
        (objetos por clase)."""
        try:
            self.wait()
        finally:
            self.close()
        count = {}
        for s in self._shapes:
            count[s["cls"]] = count.get(s["cls"], 0) + 1
        return {"output": self.output, "class_property": self.class_property,
                "objects": len(self._shapes), "classes": count}

    def close(self):
        """Cierra el panel. Lo ya guardado queda en el archivo."""
        self._finished.set()
        if self._server is not None:
            server, self._server = self._server, None
            server.shutdown()
            self._thread.join()
            server.server_close()

    def __repr__(self):
        return (f"LabelSession({self._info['mode']}, {self._info['name']!r}, "
                f"objects={len(self._shapes)}, done={self.done})")


def _finite(r):
    return [v if math.isfinite(v) else 0.0 for v in r]


def _check_shape(s, known):
    parts = [[[[float(c), float(r)] for c, r in ring] for ring in rings] for rings in s["parts"]]
    if not parts or any(not rings or any(len(g) < 3 for g in rings) for rings in parts):
        raise ValueError("polígono con menos de tres puntos")
    if not all(math.isfinite(v) for rings in parts for g in rings for p in g for v in p):
        raise ValueError("coordenada no finita")
    src = s.get("src")
    if src is not None and not (isinstance(src, int) and 0 <= src < known):
        raise ValueError("origen desconocido")
    cls = str(s["cls"]).strip()
    if not cls:
        raise ValueError("etiqueta sin clase")
    return {"cls": cls, "src": src, "parts": parts}


class _Server(ThreadingHTTPServer):
    daemon_threads = True
    # En Windows, SO_REUSEADDR dejaría a otro programa tomar el mismo puerto.
    allow_reuse_address = False


class _Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    timeout = 60

    def log_message(self, *args):
        pass

    def _send(self, code, body, kind="application/json", cache="no-store"):
        if not isinstance(body, bytes):
            body = json.dumps(body, ensure_ascii=False).encode()
        self.send_response(code)
        self.send_header("Content-Type", kind + ("" if "octet" in kind else "; charset=utf-8"))
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Cache-Control", cache)
        self.send_header("X-Content-Type-Options", "nosniff")
        self.send_header("Referrer-Policy", "no-referrer")
        self.send_header("Content-Security-Policy",
                         "default-src 'none'; script-src 'unsafe-inline'; connect-src 'self'; "
                         "style-src 'unsafe-inline'; img-src data:; frame-ancestors 'none'")
        self.end_headers()
        self.wfile.write(body)

    def _route(self):
        """Lo que sigue a la clave en la dirección, o ``None`` si no calza."""
        port = self.server.server_address[1]
        if self.headers.get("Host") not in (f"127.0.0.1:{port}", f"localhost:{port}"):
            return None
        parts = urlsplit(self.path).path.split("/")
        ok = len(parts) == 3 and secrets.compare_digest(
            parts[1].encode(), self.server.session._token.encode())
        return parts[2] if ok else None

    def _answer(self, f):
        try:
            f()
        except ConnectionError:
            self.close_connection = True  # se cerró la pestaña
        except Exception as e:  # el panel muestra el mensaje
            try:
                self._send(500, {"error": str(e) or type(e).__name__})
            except ConnectionError:
                self.close_connection = True

    def do_GET(self):
        s, route = self.server.session, self._route()

        def go():
            if route == "":
                page = os.path.join(os.path.dirname(os.path.abspath(__file__)), "label.html")
                with open(page, "rb") as f:
                    self._send(200, f.read(), "text/html")
            elif route == "state":
                self._send(200, s._state())
            elif route == "tile":
                px = s._tile(parse_qs(urlsplit(self.path).query))
                self._send(200, px, "application/octet-stream", "private, max-age=86400")
            else:
                self._send(404, {"error": "no existe"})
        self._answer(go)

    def do_POST(self):
        s, route = self.server.session, self._route()

        def go():
            size = int(self.headers.get("Content-Length") or 0)
            if route not in ("save", "finish") or not 0 < size <= _MAX_BODY:
                self.close_connection = True  # queda un cuerpo sin leer
                self._send(404, {"error": "no existe"})
                return
            refused = s._save(json.loads(self.rfile.read(size)), route == "finish")
            self._send(409 if refused else 200, {"error": refused})
        self._answer(go)


def label_segmentation(raster, output=None, classes=None, *, class_property="clase",
                       bands=None, engine=None, open_browser=True, port=0):
    """Abre un panel en el navegador para dibujar **polígonos** sobre ``raster``
    y los guarda en ``output`` (GeoJSON), listos para ``train_segmenter``::

        r = florast.label_segmentation("orto.tif", "copas.geojson", ["pino", "maleza"]).result()
        florast.train_segmenter([("orto.tif", r["output"])], "modelo.safetensors",
                                class_property=r["class_property"])

    Vuelve de inmediato con un :class:`LabelSession`; ``result()`` espera a que
    se pulse «Terminar». Todo se guarda solo a medida que se dibuja. Si
    ``output`` ya existe, se abre para corregirlo y el original queda en
    ``output + ".bak"``.

    ``output``: por defecto, el nombre de la imagen con ``_etiquetas.geojson``.
    ``classes``: nombres de las clases; en el panel se pueden agregar más.
    ``class_property``: atributo del GeoJSON que guarda la clase.
    ``bands``: las tres bandas que se ven como rojo, verde y azul, desde 1
    (por ejemplo ``(4, 3, 2)``), o una sola para verla en gris.
    """
    return LabelSession("segmentation", raster, output, classes, class_property, bands,
                        engine, open_browser, port)


def label_detection(raster, output=None, classes=None, *, class_property="clase",
                    bands=None, engine=None, open_browser=True, port=0):
    """Como :func:`label_segmentation`, pero para dibujar **cajas**, listas para
    ``train_detector``."""
    return LabelSession("detection", raster, output, classes, class_property, bands,
                        engine, open_browser, port)
