// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! RetinaNet (ResNet-50 + FPN) de torchvision en burn: la red de DeepForest.
//!
//! Carga los pesos de DeepForest (`weecology/deepforest-tree`, licencia MIT)
//! o un `state_dict()` de `torchvision.models.detection.retinanet_resnet50_fpn`.
//! Los nombres del archivo se traducen con [`KEYS`]: se quita el prefijo
//! `model.` de DeepForest y el índice `.0.` de `Conv2dNormActivation`.
//!
//! Preprocesado (el de torchvision): `valor / scale`, normalización de
//! ImageNet, redimensionado bilineal a `min_size` y relleno a múltiplo de 32.
//! El posprocesado está en [`crate::detect`].

use std::path::Path;

use burn::module::Module;
use burn::nn::PaddingConfig2d;
use burn::nn::conv::{Conv2d, Conv2dConfig};
use burn::store::{BurnToPyTorchAdapter, ModuleSnapshot, PyTorchToBurnAdapter, SafetensorsStore};
use burn::tensor::activation::{relu, sigmoid};
use burn::tensor::{Device, Distribution, Tensor, TensorData};
use florast_core::{BlockSource, CancelToken, FloRastError, Result, SourceCtx, Window};
use ndarray::{Array3, ArrayView3};

use crate::chip::read_chip_with;
use crate::detect::{
    DetectOptions, Detection, LevelOutput, Match, anchor_sizes, base_anchors, encode, grid_anchors,
    match_anchors, nms, postprocess, resize_bilinear, resize_shape,
};
use crate::grid::ChipGrid;
use crate::model::{draw_weights, rng_lock};
use crate::modelfile::ModelInfo;
use crate::resnet::{Bottleneck, FLORAST_KEYS, ResNet, TORCHVISION_KEYS};
use crate::unet::up2;

/// Reglas de nombres (archivo → FloRast).
pub const KEYS: [(&str, &str); 5] = [
    (r"^model\.", ""),
    TORCHVISION_KEYS[0],
    TORCHVISION_KEYS[1],
    (r"\.(inner_blocks|layer_blocks)\.(\d+)\.0\.", ".${1}.${2}."),
    (r"\.conv\.(\d+)\.0\.", ".conv.${1}."),
];

/// Reglas de nombres para guardar (FloRast → torchvision).
const SAVE_KEYS: [(&str, &str); 4] = [
    FLORAST_KEYS[0],
    FLORAST_KEYS[1],
    (r"\.(inner_blocks|layer_blocks)\.(\d+)\.", ".${1}.${2}.0."),
    (r"\.conv\.(\d+)\.", ".conv.${1}.0."),
];

/// Media y desviación de ImageNet (escala 0..1).
pub(crate) const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
pub(crate) const STD: [f32; 3] = [0.229, 0.224, 0.225];
/// Anclas por posición.
const ANCHORS: usize = 9;

fn conv(cin: usize, cout: usize, k: usize, stride: usize, device: &Device) -> Conv2d {
    let p = k / 2;
    Conv2dConfig::new([cin, cout], [k, k])
        .with_stride([stride, stride])
        .with_padding(PaddingConfig2d::Explicit(p, p, p, p))
        .init(device)
}

/// Niveles extra P6 y P7 (`LastLevelP6P7`, a partir de P5).
#[derive(Module, Debug)]
pub struct Extra {
    p6: Conv2d,
    p7: Conv2d,
}

/// Red piramidal de características.
#[derive(Module, Debug)]
pub struct Fpn {
    inner_blocks: Vec<Conv2d>,
    layer_blocks: Vec<Conv2d>,
    extra_blocks: Extra,
}

/// ResNet-50 + FPN.
#[derive(Module, Debug)]
pub struct Backbone {
    body: ResNet<Bottleneck>,
    fpn: Fpn,
}

/// Cabeza de clasificación.
#[derive(Module, Debug)]
pub struct ClassificationHead {
    conv: Vec<Conv2d>,
    cls_logits: Conv2d,
}

/// Cabeza de regresión de cajas.
#[derive(Module, Debug)]
pub struct RegressionHead {
    conv: Vec<Conv2d>,
    bbox_reg: Conv2d,
}

/// Las dos cabezas (compartidas entre niveles).
#[derive(Module, Debug)]
pub struct Head {
    classification_head: ClassificationHead,
    regression_head: RegressionHead,
}

/// RetinaNet.
#[derive(Module, Debug)]
pub struct RetinaNet {
    backbone: Backbone,
    head: Head,
}

fn tower(x: Tensor<4>, convs: &[Conv2d]) -> Tensor<4> {
    convs.iter().fold(x, |x, c| relu(c.forward(x)))
}

/// Ordena `[1, A·k, h, w]` como `(h, w, A, k)` (el `permute` de torchvision),
/// una fila por ancla.
fn rows(x: Tensor<4>, k: usize) -> Tensor<2> {
    let [n, _, h, w] = x.dims();
    x.reshape([n, ANCHORS, k, h * w])
        .permute([0, 3, 1, 2])
        .reshape([n * h * w * ANCHORS, k])
}

fn values<const D: usize>(x: Tensor<D>) -> Result<Vec<f32>> {
    x.into_data()
        .try_into_vec::<f32>()
        .map_err(|e| FloRastError::internal(format!("salida de la red: {e:?}")))
}

/// Salida de un nivel, todavía en tensores: logits y regresión.
type Raw = (Tensor<4>, Tensor<4>);

impl RetinaNet {
    /// FPN y cabezas a partir de los mapas `c3`, `c4` y `c5` de la ResNet.
    fn neck(&self, [c3, c4, c5]: [Tensor<4>; 3]) -> Result<Vec<Raw>> {
        let fpn = &self.backbone.fpn;
        let ([i0, i1, i2], [l0, l1, l2]) = (&fpn.inner_blocks[..], &fpn.layer_blocks[..]) else {
            return Err(FloRastError::internal("FPN incompleta"));
        };
        let in5 = i2.forward(c5);
        let in4 = i1.forward(c4) + up2(in5.clone());
        let in3 = i0.forward(c3) + up2(in4.clone());
        let p5 = l2.forward(in5);
        let p4 = l1.forward(in4);
        let p3 = l0.forward(in3);
        let p6 = fpn.extra_blocks.p6.forward(p5.clone());
        let p7 = fpn.extra_blocks.p7.forward(relu(p6.clone()));
        let (c, r) = (&self.head.classification_head, &self.head.regression_head);
        Ok([p3, p4, p5, p6, p7]
            .into_iter()
            .map(|p| {
                (
                    c.cls_logits.forward(tower(p.clone(), &c.conv)),
                    r.bbox_reg.forward(tower(p, &r.conv)),
                )
            })
            .collect())
    }
}

/// RetinaNet lista para detectar.
#[derive(Debug)]
pub struct RetinaNetModel {
    net: RetinaNet,
    classes: usize,
    device: Device,
}

impl RetinaNetModel {
    /// Red con pesos aleatorios para `classes` clases (DeepForest: 1).
    pub fn new(classes: usize) -> Result<Self> {
        let _rng = rng_lock();
        let m = Self::lazy(classes, Device::flex())?;
        draw_weights(&m.net);
        Ok(m)
    }

    /// Red con los pesos sin sortear todavía (ver [`rng_lock`]).
    fn lazy(classes: usize, d: Device) -> Result<Self> {
        if classes == 0 {
            return Err(FloRastError::InvalidInput("se necesita al menos una clase".into()));
        }
        let tower = || (0..4).map(|_| conv(256, 256, 3, 1, &d)).collect::<Vec<_>>();
        let net = RetinaNet {
            backbone: Backbone {
                body: ResNet::new(3, [3, 4, 6, 3], &d),
                fpn: Fpn {
                    inner_blocks: [512, 1024, 2048].map(|c| conv(c, 256, 1, 1, &d)).into(),
                    layer_blocks: (0..3).map(|_| conv(256, 256, 3, 1, &d)).collect(),
                    extra_blocks: Extra {
                        p6: conv(256, 256, 3, 2, &d),
                        p7: conv(256, 256, 3, 2, &d),
                    },
                },
            },
            head: Head {
                classification_head: ClassificationHead {
                    conv: tower(),
                    cls_logits: conv(256, ANCHORS * classes, 3, 1, &d),
                },
                regression_head: RegressionHead {
                    conv: tower(),
                    bbox_reg: conv(256, ANCHORS * 4, 3, 1, &d),
                },
            },
        };
        Ok(Self {
            net,
            classes,
            device: d,
        })
    }

    /// Carga pesos de DeepForest o de torchvision (`state_dict()` en
    /// safetensors). Falta de un solo tensor = error.
    pub fn load_safetensors(classes: usize, path: impl AsRef<Path>) -> Result<Self> {
        Ok(Self::load_on(classes, path.as_ref(), Device::flex(), None)?.0)
    }

    /// Como [`RetinaNetModel::load_safetensors`], en un dispositivo con
    /// autodiff. Si el archivo es de un modelo con otro número de clases, la
    /// capa que clasifica empieza de cero, con pesos que dependen solo de
    /// `seed`; el segundo valor dice si pasó.
    pub fn load_for_training(
        classes: usize,
        path: impl AsRef<Path>,
        seed: u64,
    ) -> Result<(Self, bool)> {
        Self::load_on(classes, path.as_ref(), Device::flex().autodiff(), Some(seed))
    }

    /// Con `seed` se acepta un archivo con otras clases.
    fn load_on(classes: usize, path: &Path, d: Device, seed: Option<u64>) -> Result<(Self, bool)> {
        let other_classes = seed.is_some();
        let _rng = rng_lock();
        if let Some(seed) = seed {
            d.seed(seed);
        }
        let mut m = Self::lazy(classes, d)?;
        if other_classes {
            m.reset_classifier();
        }
        let mut store = SafetensorsStore::from_file(path.to_path_buf())
            .with_from_adapter(PyTorchToBurnAdapter)
            .allow_partial(true)
            // burn cortaría ante cualquier diferencia de forma; con otras
            // clases se espera una, y los errores se revisan todos abajo.
            .validate(!other_classes);
        for (a, b) in KEYS {
            store = store.with_key_remapping(a, b);
        }
        let r = m
            .net
            .load_from(&mut store)
            .map_err(|e| FloRastError::InvalidInput(format!("pesos '{}': {e}", path.display())))?;
        let head = "head.classification_head.cls_logits.";
        let mismatch = r
            .errors
            .iter()
            .filter(|e| {
                matches!(e, burn::store::ApplyError::ShapeMismatch { path, .. } if path.starts_with(head))
            })
            .count();
        let expected = |k: &String| mismatch > 0 && k.starts_with(head);
        let tolerated = other_classes
            && mismatch == r.errors.len()
            && r.missing.iter().all(|m| expected(&m.0));
        if !tolerated && (!r.missing.is_empty() || !r.errors.is_empty()) {
            return Err(FloRastError::InvalidInput(format!(
                "pesos '{}' no calzan con una RetinaNet de {classes} clase(s): faltan {:?}; errores {:?}",
                path.display(),
                r.missing.iter().map(|m| &m.0).collect::<Vec<_>>(),
                r.errors
            )));
        }
        Ok((m, mismatch > 0))
    }

    /// Capa de clasificación nueva, con el inicio de torchvision: casi todo
    /// es fondo (probabilidad 0,01), para que la pérdida no explote.
    fn reset_classifier(&mut self) {
        let c = &mut self.net.head.classification_head.cls_logits;
        c.weight = c
            .weight
            .clone()
            .map(|w| w.random_like(Distribution::Normal(0.0, 0.01)));
        c.bias = c
            .bias
            .take()
            .map(|b| b.map(|b| b.full_like(-(0.99f32 / 0.01).ln())));
    }

    /// Guarda la red con los nombres de torchvision y los metadatos `info`.
    /// [`RetinaNetModel::load_safetensors`] la vuelve a leer.
    pub fn save_safetensors(&self, path: impl AsRef<Path>, info: &ModelInfo) -> Result<()> {
        let path = path.as_ref();
        let meta = serde_json::to_string(info)
            .map_err(|e| FloRastError::internal(format!("metadatos: {e}")))?;
        let tmp = path.with_extension("safetensors.tmp");
        let mut store = SafetensorsStore::from_file(tmp.clone())
            .with_to_adapter(BurnToPyTorchAdapter)
            .metadata("florast", meta);
        for (a, b) in SAVE_KEYS {
            store = store.with_key_remapping(a, b);
        }
        self.net
            .valid()
            .save_into(&mut store)
            .map_err(|e| FloRastError::InvalidInput(format!("guardar '{}': {e}", path.display())))?;
        std::fs::rename(&tmp, path).map_err(|e| FloRastError::io(path, e))
    }

    /// Copia lista para detectar (sin autodiff).
    pub fn to_inference(&self) -> Self {
        Self {
            net: self.net.valid(),
            classes: self.classes,
            device: Device::flex(),
        }
    }

    /// Red interna.
    pub(crate) fn net(&self) -> &RetinaNet {
        &self.net
    }

    /// Reemplaza la red interna (tras un paso del optimizador).
    pub(crate) fn set_net(&mut self, net: RetinaNet) {
        self.net = net;
    }

    /// Parámetros de la ResNet-50, que no se entrenan.
    pub fn num_frozen(&self) -> usize {
        self.net.backbone.body.num_params()
    }

    /// Mapas `c3`, `c4` y `c5` de la ResNet, para [`RetinaNetModel::loss`].
    pub fn features(&self, x: Tensor<4>) -> [Tensor<4>; 3] {
        let f = self.net.backbone.body.features(x);
        [f.c3, f.c4, f.c5]
    }

    /// Pérdida de RetinaNet (la de torchvision) en una imagen: focal
    /// (α 0,25, γ 2) para la clase y L1 para la caja, ambas divididas por el
    /// número de anclas con objeto. Devuelve `(clase, caja)`.
    ///
    /// `features` son los mapas de [`RetinaNetModel::features`]; vienen de
    /// afuera y se copian sin su historia, así que la ResNet queda fija.
    /// `boxes` está en píxeles de la imagen rellenada, `padded` = `(alto,
    /// ancho)`.
    pub fn loss(
        &self,
        features: [Tensor<4>; 3],
        padded: (usize, usize),
        boxes: &[([f32; 4], usize)],
    ) -> Result<(Tensor<1>, Tensor<1>)> {
        let k = self.classes;
        if boxes.iter().any(|(_, c)| *c >= k) {
            return Err(FloRastError::internal("caja de una clase que no existe"));
        }
        let detached = features.map(|f| Tensor::<4>::from_data(f.into_data(), &self.device));
        let levels = self.net.neck(detached)?;
        let mut anchors = Vec::new();
        for ((c, _), size) in levels.iter().zip(anchor_sizes()) {
            let [_, _, h, w] = c.dims();
            let step = (padded.0 / h.max(1), padded.1 / w.max(1));
            anchors.extend(grid_anchors(&base_anchors(&size), h, w, step.0, step.1));
        }
        let n = anchors.len();
        let rects: Vec<[f32; 4]> = boxes.iter().map(|b| b.0).collect();
        let (mut cls, mut counts) = (vec![0f32; n * k], vec![1f32; n * k]);
        let (mut reg, mut inside) = (vec![0f32; n * 4], vec![0f32; n * 4]);
        let mut objects = 0usize;
        for (i, m) in match_anchors(&anchors, &rects).into_iter().enumerate() {
            match m {
                Match::Object(j) => {
                    objects += 1;
                    cls[i * k + boxes[j].1] = 1.0;
                    reg[i * 4..i * 4 + 4].copy_from_slice(&encode(anchors[i], rects[j]));
                    inside[i * 4..i * 4 + 4].fill(1.0);
                }
                Match::Background => {}
                Match::Ignore => counts[i * k..(i + 1) * k].fill(0.0),
            }
        }
        let t = |v: Vec<f32>, c: usize| {
            Tensor::<2>::from_data(TensorData::new(v, [n, c]), &self.device)
        };
        let (cls, counts, reg, inside) = (t(cls, k), t(counts, k), t(reg, 4), t(inside, 4));
        let (l, r): (Vec<_>, Vec<_>) = levels
            .into_iter()
            .map(|(c, r)| (rows(c, k), rows(r, 4)))
            .unzip();
        let (l, r) = (Tensor::cat(l, 0), Tensor::cat(r, 0));
        // Entropía cruzada binaria a partir de los logits, estable.
        let ce = relu(l.clone()) - l.clone() * cls.clone() + l.clone().abs().neg().exp().log1p();
        let p = sigmoid(l);
        // Probabilidad de la respuesta equivocada (1 − p_t) y peso α.
        let miss = p.clone() + cls.clone() - p * cls.clone() * 2.0;
        let alpha = cls * -0.5 + 0.75;
        let norm = objects.max(1) as f32;
        let focal = (ce * miss.square() * alpha * counts).sum().div_scalar(norm);
        let l1 = ((r - reg).abs() * inside).sum().div_scalar(norm);
        Ok((focal, l1))
    }

    /// Cota de memoria para entrenar con imágenes de `h × w` ya
    /// redimensionadas: la ResNet solo infiere; de la FPN y las cabezas se
    /// guardan las activaciones y sus gradientes. **No medida**.
    pub fn train_scratch_bytes(h: usize, w: usize) -> u64 {
        let px: u64 = [8, 16, 32, 64, 128]
            .map(|s: usize| (h.div_ceil(s) * w.div_ceil(s)) as u64)
            .iter()
            .sum();
        // 16 convoluciones-equivalentes con su relu (dos torres de 4), la FPN,
        // y una ventana 3×3 desplegada como temporal.
        let neck = 4 * px * 256 * (2 * (16 + 4) + 2 * 9);
        Self::scratch_bytes(h, w) + neck
    }

    /// Clases.
    pub fn classes(&self) -> usize {
        self.classes
    }

    /// Parámetros.
    pub fn num_params(&self) -> usize {
        self.net.num_params()
    }

    /// Cota de memoria de trabajo para una imagen redimensionada de `h × w`
    /// (bytes): mapas de la ResNet-50 (incluidos los internos de cada
    /// bloque), de la FPN y de las cabezas, ×3 por temporales. **No medida**.
    pub fn scratch_bytes(h: usize, w: usize) -> u64 {
        let px = |s: usize| (h.div_ceil(s) * w.div_ceil(s)) as u64;
        let body = 64 * px(2) + (64 + 64 + 256) * px(4) + (128 + 128 + 512) * px(8)
            + (256 + 256 + 1024) * px(16)
            + (512 + 512 + 2048) * px(32);
        let fpn: u64 = 256 * 2 * (px(8) + px(16) + px(32) + px(64) + px(128));
        let heads = 256 * 3 * px(8);
        (3 * (body + fpn + heads) + 3 * px(1)) * 4
    }

    /// Salida cruda de los 5 niveles para un lote de una imagen ya
    /// normalizada `[1, 3, h, w]` (`h`, `w` múltiplos de 32).
    pub fn levels(&self, x: Tensor<4>) -> Result<Vec<LevelOutput>> {
        self.net
            .neck(self.features(x))?
            .into_iter()
            .map(|(c, r)| {
                let [_, _, h, w] = c.dims();
                Ok(LevelOutput {
                    logits: values(rows(c, self.classes))?,
                    regression: values(rows(r, 4))?,
                    h,
                    w,
                })
            })
            .collect()
    }

    /// Prepara una imagen RGB `(3, h, w)` como torchvision: divide por
    /// `opts.scale`, normaliza, redimensiona y rellena con ceros a múltiplo
    /// de 32. Devuelve la imagen y su tamaño sin relleno.
    pub fn preprocess(
        img: ArrayView3<'_, f32>,
        opts: &DetectOptions,
    ) -> Result<(Array3<f32>, (usize, usize))> {
        let (b, h, w) = img.dim();
        if b != 3 || h == 0 || w == 0 {
            return Err(FloRastError::InvalidInput(format!(
                "la detección necesita 3 bandas RGB (hay {b}, {h}×{w})"
            )));
        }
        let mut n = Array3::<f32>::zeros((3, h, w));
        for ((k, r, c), v) in img.indexed_iter() {
            let v = if v.is_finite() { *v } else { 0.0 };
            n[[k, r, c]] = (v / opts.scale - MEAN[k]) / STD[k];
        }
        let (oh, ow) = resize_shape(h, w, opts.min_size, opts.max_size);
        let r = resize_bilinear(n.view(), oh, ow);
        let (ph, pw) = (oh.div_ceil(32) * 32, ow.div_ceil(32) * 32);
        let mut p = Array3::<f32>::zeros((3, ph, pw));
        for ((k, rr, c), v) in r.indexed_iter() {
            p[[k, rr, c]] = *v;
        }
        Ok((p, (oh, ow)))
    }

    /// Detecta en una imagen RGB `(3, h, w)` (valores en la escala del
    /// ráster; NaN = 0). Cajas en píxeles de la imagen de entrada.
    pub fn detect(&self, img: ArrayView3<'_, f32>, opts: &DetectOptions) -> Result<Vec<Detection>> {
        let (_, h, w) = img.dim();
        let (p, (oh, ow)) = Self::preprocess(img, opts)?;
        let (_, ph, pw) = p.dim();
        let x = Tensor::<4>::from_data(
            TensorData::new(p.into_raw_vec_and_offset().0, [1, 3, ph, pw]),
            &self.device,
        );
        let levels = self.levels(x)?;
        let mut d = postprocess(&levels, self.classes, (oh, ow), (ph, pw), opts)?;
        // `resize_boxes` de torchvision: escala original / redimensionada.
        let (sy, sx) = (h as f32 / oh as f32, w as f32 / ow as f32);
        for b in &mut d {
            b.x0 *= sx;
            b.x1 *= sx;
            b.y0 *= sy;
            b.y1 *= sy;
        }
        Ok(d)
    }
}

impl RetinaNetModel {
    /// Detecta en todo un ráster RGB (bandas 1 a 3) recorriéndolo en parches
    /// de `opts.patch` con solape `opts.patch_overlap`, como `predict_tile`
    /// de DeepForest, y une los parches con una NMS de `opts.tile_nms`. Cada
    /// parche reserva su memoria (lectura y red) en `ctx.budget`. Cajas en
    /// píxeles del ráster.
    pub async fn detect_raster(
        &self,
        src: &dyn BlockSource,
        opts: &DetectOptions,
        ctx: &SourceCtx<'_>,
        cancel: &CancelToken,
    ) -> Result<Vec<Detection>> {
        self.detect_raster_progress(src, opts, ctx, cancel, &|_, _| {})
            .await
    }

    /// Como [`RetinaNetModel::detect_raster`], avisando `(parches hechos,
    /// total)` tras cada parche.
    pub async fn detect_raster_progress(
        &self,
        src: &dyn BlockSource,
        opts: &DetectOptions,
        ctx: &SourceCtx<'_>,
        cancel: &CancelToken,
        progress: &(dyn Fn(usize, usize) + Sync),
    ) -> Result<Vec<Detection>> {
        let spec = src.spec();
        if spec.bands < 3 {
            return Err(FloRastError::InvalidInput(format!(
                "la detección necesita 3 bandas RGB y el ráster tiene {}",
                spec.bands
            )));
        }
        let (w, h) = (spec.width, spec.height);
        if !(0.0..1.0).contains(&opts.patch_overlap) || opts.patch == 0 {
            return Err(FloRastError::InvalidInput(
                "parche ≥ 1 y solape en [0, 1)".into(),
            ));
        }
        let size = opts.patch.min(w).min(h);
        let windows: Vec<Window> = if w <= opts.patch && h <= opts.patch {
            vec![Window::new(0, 0, w, h)]
        } else {
            let stride = ((size as f32 * (1.0 - opts.patch_overlap)) as usize).max(1);
            ChipGrid::new(w, h, size, stride)?.windows().collect()
        };
        let mut all = Vec::new();
        let total = windows.len();
        progress(0, total);
        for (i, win) in windows.into_iter().enumerate() {
            cancel.check()?;
            let (oh, ow) = resize_shape(win.height, win.width, opts.min_size, opts.max_size);
            let need = Self::scratch_bytes(oh.div_ceil(32) * 32, ow.div_ceil(32) * 32);
            ctx.budget.check_fits(need, "la red de detección")?;
            let _memory =
                ctx.budget
                    .try_reserve(need)
                    .ok_or_else(|| FloRastError::OutOfMemory {
                        needed: need,
                        context: "la red de detección: baje `patch` o aumente el límite".into(),
                    })?;
            let chip = read_chip_with(src, win, ctx, cancel, opts.use_nodata).await?;
            let rgb = chip.image.slice_axis(
                ndarray::Axis(0),
                ndarray::Slice::from(0..3usize),
            );
            for mut d in self.detect(rgb, opts)? {
                d.x0 += win.col as f32;
                d.x1 += win.col as f32;
                d.y0 += win.row as f32;
                d.y1 += win.row as f32;
                all.push(d);
            }
            progress(i + 1, total);
        }
        Ok(nms(all, opts.tile_nms))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn param_count_matches_torchvision() {
        // torchvision retinanet_resnet50_fpn (91 clases) declara 34 014 999
        // parámetros, sin γ/β de BatchNorm (FrozenBatchNorm2d los guarda como
        // búferes): 26 560 canales × 2 = 53 120. Con 1 clase, cls_logits pasa
        // de 819 a 9 salidas: − 810·(256·9 + 1) = − 1 867 050.
        // 34 014 999 + 53 120 − 1 867 050 = 32 201 069 (burn cuenta γ/β), más
        // la media y la varianza de BatchNorm, que burn también cuenta: + 53 120.
        let m = RetinaNetModel::new(1).unwrap();
        assert_eq!(m.num_params(), 32_201_069 + 53_120);
    }
}
