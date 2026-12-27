// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Detección de objetos con cajas: la geometría de RetinaNet tal como la hace
//! torchvision (y por lo tanto DeepForest), en Rust puro y sin red neuronal.
//!
//! - [`base_anchors`] / [`grid_anchors`]: las 9 anclas por posición (3 tamaños
//!   × 3 proporciones) de `torchvision.models.detection.anchor_utils`.
//! - [`decode`]: `BoxCoder.decode_single` con pesos (1, 1, 1, 1).
//! - [`nms`]: supresión de no máximos (`torchvision.ops.nms`).
//! - [`resize_bilinear`]: `F.interpolate(mode="bilinear", align_corners=False)`.
//! - [`postprocess`]: umbral, top-k por nivel, NMS y límite de detecciones
//!   (`RetinaNet.postprocess_detections`).
//! - [`to_geojson`]: las cajas en coordenadas del mapa.
//!
//! La red (feature `nn`) está en `retinanet.rs`.

use florast_core::{Affine, Crs, FloRastError, Result};
use ndarray::{Array3, ArrayView3};
use serde::Serialize;

/// Una caja detectada, en píxeles de la imagen (`x` columna, `y` fila; `x1`,
/// `y1` excluyentes como en torchvision).
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Detection {
    /// Borde izquierdo.
    pub x0: f32,
    /// Borde superior.
    pub y0: f32,
    /// Borde derecho.
    pub x1: f32,
    /// Borde inferior.
    pub y1: f32,
    /// Puntaje (0 a 1).
    pub score: f32,
    /// Clase (0 = la primera clase del modelo).
    pub class: usize,
}

impl Detection {
    fn area(&self) -> f32 {
        (self.x1 - self.x0) * (self.y1 - self.y0)
    }

    /// Intersección sobre unión con `o`.
    pub fn iou(&self, o: &Detection) -> f32 {
        let w = (self.x1.min(o.x1) - self.x0.max(o.x0)).max(0.0);
        let h = (self.y1.min(o.y1) - self.y0.max(o.y0)).max(0.0);
        let inter = w * h;
        let union = self.area() + o.area() - inter;
        if union > 0.0 { inter / union } else { 0.0 }
    }
}

/// Opciones de detección. Los valores por defecto son los de DeepForest
/// (`score_thresh` 0,1, `nms_thresh` 0,05, parches de 400 con 5 % de
/// solape y NMS entre parches 0,15) y los de torchvision (`min_size` 800,
/// `max_size` 1333, top-k 1000, 300 detecciones).
#[derive(Debug, Clone, PartialEq)]
pub struct DetectOptions {
    /// Puntaje mínimo.
    pub score_thresh: f32,
    /// IoU de la NMS dentro de un parche.
    pub nms_thresh: f32,
    /// Candidatos por nivel antes de la NMS.
    pub topk: usize,
    /// Detecciones máximas por parche.
    pub max_detections: usize,
    /// Lado menor tras el redimensionado.
    pub min_size: usize,
    /// Lado mayor máximo tras el redimensionado.
    pub max_size: usize,
    /// Lado del parche al recorrer un ráster grande.
    pub patch: usize,
    /// Solape entre parches (fracción).
    pub patch_overlap: f32,
    /// IoU de la NMS entre parches.
    pub tile_nms: f32,
    /// Valor que se divide a cada banda antes de normalizar (255 para 8 bits).
    pub scale: f32,
    /// Respetar el nodata del ráster (los píxeles nodata entran a la red como
    /// 0). Por defecto `false`, como DeepForest, que no lo mira: en fotos RGB
    /// de 8 bits el nodata suele ser 255, que también es un color válido.
    pub use_nodata: bool,
}

impl Default for DetectOptions {
    fn default() -> Self {
        Self {
            score_thresh: 0.1,
            nms_thresh: 0.05,
            topk: 1000,
            max_detections: 300,
            min_size: 800,
            max_size: 1333,
            patch: 400,
            patch_overlap: 0.05,
            tile_nms: 0.15,
            scale: 255.0,
            use_nodata: false,
        }
    }
}

/// Tamaños de ancla por nivel (P3..P7): `(x, ⌊x·2^⅓⌋, ⌊x·2^⅔⌋)`.
pub fn anchor_sizes() -> [[f32; 3]; 5] {
    [32u32, 64, 128, 256, 512].map(|x| {
        let f = |e: f64| (f64::from(x) * 2f64.powf(e)) as u32 as f32;
        [x as f32, f(1.0 / 3.0), f(2.0 / 3.0)]
    })
}

/// Proporciones (alto/ancho) de las anclas.
pub const ASPECT_RATIOS: [f32; 3] = [0.5, 1.0, 2.0];

/// Anclas centradas en el origen para un nivel, en el orden de torchvision
/// (proporción por fuera, tamaño por dentro), redondeadas (empate al par).
pub fn base_anchors(sizes: &[f32; 3]) -> Vec<[f32; 4]> {
    let mut v = Vec::with_capacity(9);
    for ar in ASPECT_RATIOS {
        let h = ar.sqrt();
        let w = 1.0 / h;
        for s in sizes {
            let (ws, hs) = (w * s, h * s);
            v.push([-ws, -hs, ws, hs].map(|c| (c / 2.0).round_ties_even()));
        }
    }
    v
}

/// Anclas de un mapa de `gh × gw` con paso `(sh, sw)`: filas por fuera,
/// columnas y luego anclas por dentro (el orden de la salida de la red).
pub fn grid_anchors(base: &[[f32; 4]], gh: usize, gw: usize, sh: usize, sw: usize) -> Vec<[f32; 4]> {
    let mut v = Vec::with_capacity(gh * gw * base.len());
    for r in 0..gh {
        for c in 0..gw {
            let (x, y) = ((c * sw) as f32, (r * sh) as f32);
            for a in base {
                v.push([x + a[0], y + a[1], x + a[2], y + a[3]]);
            }
        }
    }
    v
}

/// Límite de `dw`, `dh` (`ln(1000/16)`).
const BBOX_CLIP: f32 = 4.135_166_6;

/// Caja a partir de un ancla y la regresión `(dx, dy, dw, dh)`.
pub fn decode(anchor: [f32; 4], rel: [f32; 4]) -> [f32; 4] {
    let w = anchor[2] - anchor[0];
    let h = anchor[3] - anchor[1];
    let cx = anchor[0] + 0.5 * w;
    let cy = anchor[1] + 0.5 * h;
    let pcx = rel[0] * w + cx;
    let pcy = rel[1] * h + cy;
    let pw = rel[2].min(BBOX_CLIP).exp() * w;
    let ph = rel[3].min(BBOX_CLIP).exp() * h;
    [pcx - 0.5 * pw, pcy - 0.5 * ph, pcx + 0.5 * pw, pcy + 0.5 * ph]
}

/// Regresión `(dx, dy, dw, dh)` que lleva `anchor` a `b` (la inversa de
/// [`decode`]).
pub fn encode(anchor: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (w, h) = (anchor[2] - anchor[0], anchor[3] - anchor[1]);
    let (gw, gh) = (b[2] - b[0], b[3] - b[1]);
    [
        (b[0] + 0.5 * gw - anchor[0] - 0.5 * w) / w,
        (b[1] + 0.5 * gh - anchor[1] - 0.5 * h) / h,
        (gw / w).ln(),
        (gh / h).ln(),
    ]
}

/// Papel de un ancla al entrenar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Match {
    /// Debe encontrar el objeto con ese índice.
    Object(usize),
    /// Fondo.
    Background,
    /// IoU dudoso: no cuenta en la pérdida.
    Ignore,
}

/// Asigna cada ancla a un objeto, como el `Matcher` de RetinaNet en
/// torchvision: IoU ≥ 0,5 con su mejor objeto = objeto; < 0,4 = fondo; entre
/// ambos no cuenta. Además, las anclas con el mayor IoU de cada objeto se
/// quedan con su mejor objeto aunque no lleguen a 0,5, para que ninguno
/// quede sin ancla.
pub fn match_anchors(anchors: &[[f32; 4]], boxes: &[[f32; 4]]) -> Vec<Match> {
    let area = |b: &[f32; 4]| (b[2] - b[0]) * (b[3] - b[1]);
    let iou = |a: &[f32; 4], b: &[f32; 4]| {
        let w = (a[2].min(b[2]) - a[0].max(b[0])).max(0.0);
        let h = (a[3].min(b[3]) - a[1].max(b[1])).max(0.0);
        let i = w * h;
        i / (area(a) + area(b) - i)
    };
    let mut top = vec![0f32; boxes.len()];
    let best: Vec<(usize, f32)> = anchors
        .iter()
        .map(|a| {
            let mut m = (0, 0f32);
            for (j, b) in boxes.iter().enumerate() {
                let v = iou(a, b);
                if v > m.1 {
                    m = (j, v);
                }
                if let Some(t) = top.get_mut(j) {
                    *t = t.max(v);
                }
            }
            m
        })
        .collect();
    anchors
        .iter()
        .zip(best)
        .map(|(a, (j, v))| {
            let favourite = || {
                boxes
                    .iter()
                    .zip(&top)
                    .any(|(b, t)| *t > 0.0 && iou(a, b) == *t)
            };
            if v >= 0.5 || (v > 0.0 && favourite()) {
                Match::Object(j)
            } else if v < 0.4 {
                Match::Background
            } else {
                Match::Ignore
            }
        })
        .collect()
}

/// Calidad de las detecciones de un conjunto de imágenes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct DetectMetrics {
    /// Precisión media (área bajo la curva precisión–exhaustividad),
    /// promediada entre las clases con objetos: mAP al IoU pedido.
    pub map: Option<f64>,
    /// De lo detectado, cuánto era un objeto.
    pub precision: Option<f64>,
    /// De los objetos, cuántos se encontraron.
    pub recall: Option<f64>,
    /// Objetos reales.
    pub objects: usize,
    /// Detecciones.
    pub detected: usize,
}

/// Evalúa `(detecciones, verdad)` de cada imagen con un acierto = IoU ≥
/// `iou`, misma clase y uno a uno. La precisión media usa todos los puntos de
/// la curva, con la envolvente decreciente (como VOC desde 2010).
pub fn evaluate_boxes(
    images: &[(Vec<Detection>, Vec<Detection>)],
    classes: usize,
    iou: f32,
) -> DetectMetrics {
    let ratio = |a: usize, b: usize| (b > 0).then(|| a as f64 / b as f64);
    let (mut aps, mut hits, mut detected, mut objects) = (Vec::new(), 0, 0, 0);
    for k in 0..classes {
        // (puntaje, acierto) de todas las imágenes.
        let mut all: Vec<(f32, bool)> = Vec::new();
        let mut n = 0;
        for (pred, truth) in images {
            let t: Vec<&Detection> = truth.iter().filter(|b| b.class == k).collect();
            let mut p: Vec<&Detection> = pred.iter().filter(|b| b.class == k).collect();
            p.sort_by(|a, b| b.score.total_cmp(&a.score));
            n += t.len();
            let mut used = vec![false; t.len()];
            for d in p {
                let best = t
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !used[*i])
                    .map(|(i, t)| (i, d.iou(t)))
                    .filter(|(_, v)| *v >= iou)
                    .max_by(|a, b| a.1.total_cmp(&b.1));
                if let Some((i, _)) = best {
                    used[i] = true;
                }
                all.push((d.score, best.is_some()));
            }
        }
        all.sort_by(|a, b| b.0.total_cmp(&a.0));
        hits += all.iter().filter(|x| x.1).count();
        detected += all.len();
        objects += n;
        if n == 0 {
            continue;
        }
        let mut tp = 0;
        let curve: Vec<(bool, f64)> = all
            .iter()
            .enumerate()
            .map(|(i, (_, hit))| {
                tp += usize::from(*hit);
                (*hit, f64::from(tp as u32) / (i + 1) as f64)
            })
            .collect();
        // Cada acierto suma 1/n de exhaustividad con la mejor precisión que
        // se alcanza desde ahí en adelante.
        let (mut ap, mut envelope) = (0.0, 0f64);
        for (hit, p) in curve.iter().rev() {
            envelope = envelope.max(*p);
            if *hit {
                ap += envelope / n as f64;
            }
        }
        aps.push(ap);
    }
    DetectMetrics {
        map: (!aps.is_empty()).then(|| aps.iter().sum::<f64>() / aps.len() as f64),
        precision: ratio(hits, detected),
        recall: ratio(hits, objects),
        objects,
        detected,
    }
}

/// Supresión de no máximos por clase: de mayor a menor puntaje (empates en
/// el orden de entrada), descarta las cajas con IoU `> thresh` con una ya
/// aceptada de la misma clase.
pub fn nms(mut d: Vec<Detection>, thresh: f32) -> Vec<Detection> {
    d.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut keep: Vec<Detection> = Vec::with_capacity(d.len());
    for x in d {
        if keep
            .iter()
            .all(|k| k.class != x.class || k.iou(&x) <= thresh)
        {
            keep.push(x);
        }
    }
    keep
}

/// Lado de salida y escala del redimensionado de torchvision
/// (`GeneralizedRCNNTransform`): el lado menor pasa a `min_size` salvo que
/// el mayor supere `max_size`.
pub fn resize_shape(h: usize, w: usize, min_size: usize, max_size: usize) -> (usize, usize) {
    // En f64, como los `float` de Python de torchvision.
    let (lo, hi) = (h.min(w) as f64, h.max(w) as f64);
    let s = (min_size as f64 / lo).min(max_size as f64 / hi);
    ((h as f64 * s).floor() as usize, (w as f64 * s).floor() as usize)
}

/// Bilineal con `align_corners=False` (la convención de PyTorch: el centro
/// del píxel `d` de salida cae en `(d + ½)·(in/out) − ½`, recortado a 0).
pub fn resize_bilinear(img: ArrayView3<'_, f32>, oh: usize, ow: usize) -> Array3<f32> {
    let (b, h, w) = img.dim();
    let idx = |n_in: usize, n_out: usize, d: usize| {
        let s = n_in as f32 / n_out as f32;
        let src = ((d as f32 + 0.5) * s - 0.5).max(0.0);
        let i0 = (src as usize).min(n_in - 1);
        let i1 = if i0 + 1 < n_in { i0 + 1 } else { i0 };
        (i0, i1, src - i0 as f32)
    };
    let rows: Vec<_> = (0..oh).map(|r| idx(h, oh, r)).collect();
    let cols: Vec<_> = (0..ow).map(|c| idx(w, ow, c)).collect();
    let mut out = Array3::<f32>::zeros((b, oh, ow));
    for k in 0..b {
        for (r, &(r0, r1, lr)) in rows.iter().enumerate() {
            for (c, &(c0, c1, lc)) in cols.iter().enumerate() {
                let top = (1.0 - lc) * img[[k, r0, c0]] + lc * img[[k, r0, c1]];
                let bot = (1.0 - lc) * img[[k, r1, c0]] + lc * img[[k, r1, c1]];
                out[[k, r, c]] = (1.0 - lr) * top + lr * bot;
            }
        }
    }
    out
}

/// Salida cruda de un nivel de la red: puntajes antes de la sigmoide
/// `(h·w·anclas, clases)` y regresiones `(h·w·anclas, 4)`, en filas.
#[derive(Debug, Clone)]
pub struct LevelOutput {
    /// Logits de clase.
    pub logits: Vec<f32>,
    /// Regresiones de caja.
    pub regression: Vec<f32>,
    /// Alto del mapa.
    pub h: usize,
    /// Ancho del mapa.
    pub w: usize,
}

/// Detecciones de una imagen redimensionada (`ih × iw`, rellenada a
/// `ph × pw`) a partir de la salida cruda de los 5 niveles.
pub fn postprocess(
    levels: &[LevelOutput],
    classes: usize,
    image: (usize, usize),
    padded: (usize, usize),
    opts: &DetectOptions,
) -> Result<Vec<Detection>> {
    let sizes = anchor_sizes();
    if levels.len() != sizes.len() || classes == 0 {
        return Err(FloRastError::internal(format!(
            "{} niveles de salida (se esperaban {})",
            levels.len(),
            sizes.len()
        )));
    }
    let mut all = Vec::new();
    for (lv, sz) in levels.iter().zip(&sizes) {
        let base = base_anchors(sz);
        let (sh, sw) = (padded.0 / lv.h.max(1), padded.1 / lv.w.max(1));
        let anchors = grid_anchors(&base, lv.h, lv.w, sh, sw);
        if lv.logits.len() != anchors.len() * classes || lv.regression.len() != anchors.len() * 4 {
            return Err(FloRastError::internal("salida de la red con forma inesperada"));
        }
        let mut cand: Vec<(f32, usize)> = lv
            .logits
            .iter()
            .enumerate()
            .map(|(i, &l)| (1.0 / (1.0 + (-l).exp()), i))
            .filter(|(s, _)| *s > opts.score_thresh)
            .collect();
        cand.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        cand.truncate(opts.topk);
        for (score, i) in cand {
            let a = i / classes;
            let rel = [0, 1, 2, 3].map(|j| lv.regression[a * 4 + j]);
            let b = decode(anchors[a], rel);
            all.push(Detection {
                x0: b[0].clamp(0.0, image.1 as f32),
                y0: b[1].clamp(0.0, image.0 as f32),
                x1: b[2].clamp(0.0, image.1 as f32),
                y1: b[3].clamp(0.0, image.0 as f32),
                score,
                class: i % classes,
            });
        }
    }
    let mut keep = nms(all, opts.nms_thresh);
    keep.truncate(opts.max_detections);
    Ok(keep)
}

/// Figura con que se dibuja cada detección en el GeoJSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Outline {
    /// La caja.
    #[default]
    Box,
    /// La elipse inscrita en la caja: aproxima mejor una copa de árbol y
    /// sirve de etiqueta inicial para corregir y entrenar una segmentación.
    Ellipse,
}

/// Lados del polígono que aproxima una elipse.
const ELLIPSE_SIDES: usize = 32;

/// GeoJSON (FeatureCollection) con un polígono por caja, en las coordenadas
/// del ráster cuyo `transform` es el de la imagen completa. `classes` da el
/// nombre de cada clase.
pub fn to_geojson(d: &[Detection], transform: &Affine, crs: &Crs, classes: &[String]) -> String {
    to_geojson_with(d, transform, crs, classes, Outline::Box)
}

/// Como [`to_geojson`], eligiendo la figura de cada detección.
pub fn to_geojson_with(
    d: &[Detection],
    transform: &Affine,
    crs: &Crs,
    classes: &[String],
    outline: Outline,
) -> String {
    let t = transform.0;
    let xy = |c: f32, r: f32| {
        let (c, r) = (f64::from(c), f64::from(r));
        [t[0] + c * t[1] + r * t[2], t[3] + c * t[4] + r * t[5]]
    };
    let feats: Vec<serde_json::Value> = d
        .iter()
        .map(|b| {
            let ring = match outline {
                Outline::Box => vec![
                    xy(b.x0, b.y0),
                    xy(b.x1, b.y0),
                    xy(b.x1, b.y1),
                    xy(b.x0, b.y1),
                    xy(b.x0, b.y0),
                ],
                Outline::Ellipse => {
                    let (cx, cy) = ((b.x0 + b.x1) / 2.0, (b.y0 + b.y1) / 2.0);
                    let (rx, ry) = ((b.x1 - b.x0) / 2.0, (b.y1 - b.y0) / 2.0);
                    (0..=ELLIPSE_SIDES)
                        .map(|i| {
                            // El último vértice repite exactamente el primero.
                            let a = std::f32::consts::TAU * (i % ELLIPSE_SIDES) as f32
                                / ELLIPSE_SIDES as f32;
                            xy(cx + rx * a.cos(), cy + ry * a.sin())
                        })
                        .collect()
                }
            };
            serde_json::json!({
                "type": "Feature",
                "properties": {
                    "score": b.score,
                    "class": classes.get(b.class).cloned().unwrap_or_else(|| b.class.to_string()),
                },
                "geometry": {"type": "Polygon", "coordinates": [ring]},
            })
        })
        .collect();
    let mut fc = serde_json::json!({"type": "FeatureCollection", "features": feats});
    if let Crs::Epsg(code) = crs
        && let Some(o) = fc.as_object_mut()
    {
        o.insert(
            "crs".into(),
            serde_json::json!({"type": "name", "properties": {"name": format!("urn:ogc:def:crs:EPSG::{code}")}}),
        );
    }
    fc.to_string()
}

/// Precisión y exhaustividad de `pred` frente a `truth` con emparejamiento
/// voraz uno a uno por puntaje (IoU ≥ `iou`), como en la evaluación de
/// DeepForest (que usa 0,4).
pub fn match_boxes(pred: &[Detection], truth: &[Detection], iou: f32) -> (usize, usize, usize) {
    let mut p: Vec<&Detection> = pred.iter().collect();
    p.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut used = vec![false; truth.len()];
    let mut tp = 0;
    for d in p {
        let best = truth
            .iter()
            .enumerate()
            .filter(|(i, _)| !used[*i])
            .map(|(i, t)| (i, d.iou(t)))
            .filter(|(_, v)| *v >= iou)
            .max_by(|a, b| a.1.total_cmp(&b.1));
        if let Some((i, _)) = best {
            used[i] = true;
            tp += 1;
        }
    }
    (tp, pred.len() - tp, truth.len() - tp)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn ellipses_become_training_labels() {
        use crate::Labels;
        use florast_core::{DType, RasterSpec, Window};
        let t = Affine::north_up(500.0, 900.0, 0.5, 0.5);
        let d = [Detection {
            x0: 10.0,
            y0: 20.0,
            x1: 50.0,
            y1: 40.0,
            score: 0.9,
            class: 0,
        }];
        let s = to_geojson_with(&d, &t, &Crs::Epsg(32719), &["arbol".into()], Outline::Ellipse);
        let layer = florast_vector::Layer::parse(&s).unwrap();
        let spec = RasterSpec::new(64, 64, 3, DType::U8, t, Crs::Epsg(32719)).unwrap();
        let l = Labels::new(&layer, &spec, Some("class"), None).unwrap();
        assert_eq!(l.names(), ["arbol"]);
        let m = l.mask(Window::new(0, 0, 64, 64));
        // Área de la elipse de semiejes 20 y 10, y nada en las esquinas.
        let area = m.iter().filter(|v| **v == 1).count() as f64;
        assert!((area - std::f64::consts::PI * 200.0).abs() < 20.0, "{area}");
        assert_eq!((m[[30, 30]], m[[21, 11]], m[[39, 49]]), (1, 0, 0));
    }

    #[test]
    fn encode_inverts_decode() {
        let (a, b) = ([10.0, 20.0, 42.0, 52.0], [5.0, 30.0, 25.0, 80.0]);
        let r = decode(a, encode(a, b));
        assert!(r.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-3), "{r:?}");
        assert_eq!(encode(a, a), [0.0; 4]);
    }

    #[test]
    fn matching_follows_thresholds_and_keeps_every_object() {
        let objects = [[0.0, 0.0, 10.0, 10.0], [100.0, 100.0, 104.0, 104.0]];
        let anchors = [
            [0.0, 0.0, 10.0, 10.0],         // IoU 1
            [0.0, 0.0, 10.0, 22.0],         // 0,4545: dudosa
            [0.0, 0.0, 10.0, 30.0],         // 0,33: fondo
            [96.0, 96.0, 112.0, 112.0],     // 0,0625, pero la mejor del segundo
            [300.0, 300.0, 310.0, 310.0],   // nada
        ];
        use Match::{Background, Ignore, Object};
        assert_eq!(
            match_anchors(&anchors, &objects),
            [Object(0), Ignore, Background, Object(1), Background]
        );
        assert_eq!(match_anchors(&anchors, &[]), [Background; 5]);
    }

    #[test]
    fn average_precision_by_hand() {
        let b = |x: f32, score: f32, class| Detection {
            x0: x,
            y0: 0.0,
            x1: x + 10.0,
            y1: 10.0,
            score,
            class,
        };
        // Clase 0: acierto, error, acierto sobre 2 objetos → ½·1 + ½·⅔.
        // Clase 1: 1 objeto sin detectar → 0. Clase 2: sin objetos, no cuenta.
        let images = [
            (vec![b(0.0, 0.9, 0), b(50.0, 0.8, 0)], vec![b(0.0, 1.0, 0)]),
            (vec![b(0.0, 0.7, 0)], vec![b(1.0, 1.0, 0), b(30.0, 1.0, 1)]),
        ];
        let m = evaluate_boxes(&images, 3, 0.5);
        assert!((m.map.unwrap() - (0.5 + 1.0 / 3.0) / 2.0).abs() < 1e-9, "{m:?}");
        assert_eq!((m.objects, m.detected), (3, 3));
        assert_eq!((m.precision, m.recall), (Some(2.0 / 3.0), Some(2.0 / 3.0)));
        assert_eq!(evaluate_boxes(&[], 1, 0.5).map, None);
    }

    #[test]
    fn anchors_match_torchvision() {
        // Fórmula de torchvision `AnchorGenerator.generate_anchors`, calculada
        // a mano; la comparación de punta a punta con torchvision está en CI.
        let sizes = anchor_sizes();
        assert_eq!(sizes[0], [32.0, 40.0, 50.0]);
        assert_eq!(sizes[4], [512.0, 645.0, 812.0]);
        let b = base_anchors(&sizes[0]);
        assert_eq!(b[0], [-23.0, -11.0, 23.0, 11.0]);
        assert_eq!(b[1], [-28.0, -14.0, 28.0, 14.0]);
        assert_eq!(b[2], [-35.0, -18.0, 35.0, 18.0]);
        assert_eq!(b[3], [-16.0, -16.0, 16.0, 16.0]);
        assert_eq!(b[4], [-20.0, -20.0, 20.0, 20.0]);
        assert_eq!(b[5], [-25.0, -25.0, 25.0, 25.0]);
        assert_eq!(b[6], [-11.0, -23.0, 11.0, 23.0]);
        let g = grid_anchors(&b, 2, 3, 8, 8);
        assert_eq!(g.len(), 2 * 3 * 9);
        // Fila 1, columna 2, ancla 3: desplazada (16, 8).
        assert_eq!(g[(3 + 2) * 9 + 3], [0.0, -8.0, 32.0, 24.0]);
    }

    #[test]
    fn decode_identity_and_nms() {
        let a = [10.0, 20.0, 30.0, 60.0];
        assert_eq!(decode(a, [0.0; 4]), a);
        let d = decode(a, [0.5, 0.0, 0.0, 100.0]);
        assert_eq!(d[0], 20.0);
        assert!((d[3] - d[1] - 40.0 * 1000.0 / 16.0).abs() < 1.0);
        let bx = |x0, score, class| Detection {
            x0,
            y0: 0.0,
            x1: x0 + 10.0,
            y1: 10.0,
            score,
            class,
        };
        let k = nms(vec![bx(0.0, 0.5, 0), bx(1.0, 0.9, 0), bx(1.0, 0.8, 1), bx(30.0, 0.1, 0)], 0.5);
        assert_eq!(k.len(), 3);
        assert_eq!(k[0].score, 0.9);
        assert_eq!(match_boxes(&k, &[bx(0.5, 1.0, 0)], 0.4), (1, 2, 0));
    }

    #[test]
    fn bilinear_matches_pytorch_doubling() {
        // F.interpolate(torch.tensor([[[[0., 1.], [2., 3.]]]]), scale_factor=2,
        //   mode="bilinear", align_corners=False, recompute_scale_factor=True)
        let x = Array3::from_shape_vec((1, 2, 2), vec![0.0, 1.0, 2.0, 3.0]).unwrap();
        let y = resize_bilinear(x.view(), 4, 4);
        let want = [
            0.0, 0.25, 0.75, 1.0, 0.5, 0.75, 1.25, 1.5, 1.5, 1.75, 2.25, 2.5, 2.0, 2.25, 2.75, 3.0,
        ];
        for (a, b) in y.iter().zip(want) {
            assert!((a - b).abs() < 1e-6, "{a} vs {b}");
        }
        assert_eq!(resize_shape(400, 400, 800, 1333), (800, 800));
        assert_eq!(resize_shape(400, 2000, 800, 1333).0, 266);
    }

    #[test]
    fn geojson_uses_map_coordinates() {
        let t = Affine::north_up(100.0, 200.0, 0.1, -0.1);
        let d = [Detection {
            x0: 0.0,
            y0: 0.0,
            x1: 10.0,
            y1: 20.0,
            score: 0.7,
            class: 0,
        }];
        let s = to_geojson(&d, &t, &Crs::Epsg(32611), &["tree".into()]);
        let v: serde_json::Value = serde_json::from_str(&s).unwrap();
        let ring = &v["features"][0]["geometry"]["coordinates"][0];
        assert_eq!(ring[2][0].as_f64().unwrap(), 101.0);
        assert_eq!(ring[2][1].as_f64().unwrap(), 198.0);
        assert_eq!(v["features"][0]["properties"]["class"], "tree");
    }
}
