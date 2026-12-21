//! U-Net en burn (backend Flex, Rust puro en CPU).
//!
//! Arquitectura (la misma de `tools/ml-ref/unet.py`, con los mismos nombres
//! de parámetros, para cargar pesos entrenados en PyTorch):
//!
//! - `enc.l` (`l = 0..=depth`): doble convolución 3×3 (sin sesgo) + BatchNorm
//!   + ReLU, con `base·2^l` canales; entre niveles, max-pool 2×2.
//! - `dec.l` (`l = depth−1..=0`): ampliación ×2 por vecino más cercano,
//!   concatenación con la salida de `enc.l` y doble convolución a `base·2^l`
//!   canales.
//! - `head`: convolución 1×1 a `classes` canales; softmax sobre las clases.
//!
//! La ampliación es exacta (repite cada píxel 2×2) y no depende de detalles
//! de interpolación que difieren entre bibliotecas.

use std::path::Path;

use burn::module::Module;
use burn::nn::conv::{Conv2d, Conv2dConfig};
use burn::nn::{BatchNorm, BatchNormConfig, PaddingConfig2d};
use burn::store::{BurnToPyTorchAdapter, ModuleSnapshot, PyTorchToBurnAdapter, SafetensorsStore};
use burn::tensor::activation::{relu, softmax};
use burn::tensor::module::max_pool2d;
use burn::tensor::ops::MaxPoolOptions;
use burn::tensor::{Device, Tensor, TensorData};
use florast_core::{FloRastError, Result};
use ndarray::{Array3, ArrayView3};

use crate::modelfile::ModelInfo;
use crate::segment::Segmenter;

/// Forma de la U-Net.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UNetConfig {
    /// Bandas de entrada.
    pub in_channels: usize,
    /// Clases de salida (2 o más).
    pub classes: usize,
    /// Canales del primer nivel.
    pub base: usize,
    /// Niveles de reducción (la tesela debe ser múltiplo de `2^depth`).
    pub depth: usize,
}

impl UNetConfig {
    fn check(&self) -> Result<()> {
        if self.in_channels == 0
            || self.classes < 2
            || self.base == 0
            || self.depth == 0
            || self.depth > 6
            || self
                .base
                .checked_shl(self.depth as u32)
                .is_none_or(|c| c > 4096)
        {
            return Err(FloRastError::InvalidInput(format!(
                "U-Net inválida: {self:?} (bandas ≥ 1, clases ≥ 2, base ≥ 1, profundidad 1 a 6)"
            )));
        }
        Ok(())
    }

    /// Canales del nivel `l`.
    fn ch(&self, l: usize) -> usize {
        self.base << l
    }

    /// Cota de la memoria de trabajo de una tesela de `t × t` (bytes).
    ///
    /// En cada nivel conviven a lo sumo la entrada del bloque, su salida
    /// intermedia, la salida guardada para el salto, la concatenación del
    /// decodificador y los temporales de la convolución (se cuentan 10
    /// mapas del ancho del nivel, más la entrada y la salida de la red).
    pub fn scratch_bytes(&self, t: usize) -> u64 {
        let mut feats = 0u64;
        for l in 0..=self.depth {
            let side = (t >> l) as u64;
            feats += self.ch(l) as u64 * side * side;
        }
        let io = (self.in_channels + 2 * self.classes) as u64 * (t * t) as u64;
        // Factor medido en CI (ver DESIGN §10 quattuordecies): no verificado aún.
        (10 * feats + io) * 4
    }
}

/// Doble convolución 3×3 con BatchNorm y ReLU.
#[derive(Module, Debug)]
pub struct DoubleConv {
    conv1: Conv2d,
    bn1: BatchNorm,
    conv2: Conv2d,
    bn2: BatchNorm,
}

impl DoubleConv {
    fn new(cin: usize, cout: usize, device: &Device) -> Self {
        let conv = |a, b| {
            Conv2dConfig::new([a, b], [3, 3])
                .with_padding(PaddingConfig2d::Explicit(1, 1, 1, 1))
                .with_bias(false)
                .init(device)
        };
        Self {
            conv1: conv(cin, cout),
            bn1: BatchNormConfig::new(cout).init(device),
            conv2: conv(cout, cout),
            bn2: BatchNormConfig::new(cout).init(device),
        }
    }

    fn forward(&self, x: Tensor<4>) -> Tensor<4> {
        let x = relu(self.bn1.forward(self.conv1.forward(x)));
        relu(self.bn2.forward(self.conv2.forward(x)))
    }
}

/// U-Net para segmentación semántica.
#[derive(Module, Debug)]
pub struct UNet {
    enc: Vec<DoubleConv>,
    dec: Vec<DoubleConv>,
    head: Conv2d,
}

/// Ampliación ×2 por vecino más cercano: `[b, c, h, w] → [b, c, 2h, 2w]`.
fn up2(x: Tensor<4>) -> Tensor<4> {
    let [b, c, h, w] = x.dims();
    x.reshape([b, c, h, 1, w, 1])
        .expand([b, c, h, 2, w, 2])
        .reshape([b, c, 2 * h, 2 * w])
}

/// Modelo listo para inferir: la red, su forma y su dispositivo.
#[derive(Debug)]
pub struct UNetModel {
    net: UNet,
    cfg: UNetConfig,
    device: Device,
}

impl UNetModel {
    /// Red con pesos iniciales aleatorios (para entrenar o probar).
    pub fn new(cfg: UNetConfig) -> Result<Self> {
        Self::on_device(cfg, Device::flex())
    }

    /// Red con pesos aleatorios en `device` (p. ej. `Device::flex().autodiff()`
    /// para entrenar).
    pub fn on_device(cfg: UNetConfig, device: Device) -> Result<Self> {
        cfg.check()?;
        let enc = (0..=cfg.depth)
            .map(|l| {
                let cin = if l == 0 {
                    cfg.in_channels
                } else {
                    cfg.ch(l - 1)
                };
                DoubleConv::new(cin, cfg.ch(l), &device)
            })
            .collect();
        let dec = (0..cfg.depth)
            .map(|l| DoubleConv::new(cfg.ch(l + 1) + cfg.ch(l), cfg.ch(l), &device))
            .collect();
        let head = Conv2dConfig::new([cfg.base, cfg.classes], [1, 1]).init(&device);
        Ok(Self {
            net: UNet { enc, dec, head },
            cfg,
            device,
        })
    }

    /// Carga pesos de un archivo safetensors escrito por PyTorch
    /// (`model.state_dict()`) o por [`UNetModel::save_safetensors`]. Falta de
    /// un solo tensor = error.
    pub fn load_safetensors(cfg: UNetConfig, path: impl AsRef<Path>) -> Result<Self> {
        let mut m = Self::new(cfg)?;
        m.load_weights(path)?;
        Ok(m)
    }

    /// Reemplaza los pesos por los de `path` (mismo formato que
    /// [`UNetModel::load_safetensors`]).
    pub fn load_weights(&mut self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let cfg = self.cfg;
        let mut store = SafetensorsStore::from_file(path.to_path_buf())
            .with_from_adapter(PyTorchToBurnAdapter)
            .allow_partial(true);
        let r = self
            .net
            .load_from(&mut store)
            .map_err(|e| FloRastError::InvalidInput(format!("pesos '{}': {e}", path.display())))?;
        if !r.missing.is_empty() || !r.errors.is_empty() {
            return Err(FloRastError::InvalidInput(format!(
                "pesos '{}' no calzan con {cfg:?}: faltan {:?}; errores {:?}",
                path.display(),
                r.missing.iter().map(|m| &m.0).collect::<Vec<_>>(),
                r.errors
            )));
        }
        Ok(())
    }

    /// Guarda los pesos (con nombres de PyTorch, que también se pueden
    /// cargar en `tools/ml-ref/unet.py`) y los metadatos `info`.
    pub fn save_safetensors(&self, path: impl AsRef<Path>, info: &ModelInfo) -> Result<()> {
        let path = path.as_ref();
        let meta = serde_json::to_string(info)
            .map_err(|e| FloRastError::internal(format!("metadatos: {e}")))?;
        // Se escribe a un temporal y se renombra: un corte a mitad de camino
        // no deja un modelo roto con el nombre final.
        let tmp = path.with_extension("safetensors.tmp");
        let mut store = SafetensorsStore::from_file(tmp.clone())
            .with_to_adapter(BurnToPyTorchAdapter)
            .metadata("florast", meta);
        self.net.valid().save_into(&mut store).map_err(|e| {
            FloRastError::InvalidInput(format!("guardar '{}': {e}", path.display()))
        })?;
        std::fs::rename(&tmp, path).map_err(|e| FloRastError::io(path, e))
    }

    /// Red interna (para entrenar).
    pub(crate) fn net(&self) -> &UNet {
        &self.net
    }

    /// Reemplaza la red interna (tras un paso del optimizador).
    pub(crate) fn set_net(&mut self, net: UNet) {
        self.net = net;
    }

    /// Dispositivo de la red.
    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Copia lista para inferir (sin autodiff ni modo entrenamiento).
    pub fn to_inference(&self) -> UNetModel {
        UNetModel {
            net: self.net.valid(),
            cfg: self.cfg,
            device: Device::flex(),
        }
    }

    /// Número de parámetros entrenables.
    pub fn num_params(&self) -> usize {
        self.net.num_params()
    }

    /// Forma de la red.
    pub fn config(&self) -> UNetConfig {
        self.cfg
    }

    /// Probabilidades `[n, clases, h, w]` de un lote `[n, bandas, h, w]`.
    pub fn forward(&self, x: Tensor<4>) -> Tensor<4> {
        softmax(self.logits(x), 1)
    }

    /// Salida antes del softmax.
    pub fn logits(&self, x: Tensor<4>) -> Tensor<4> {
        let pool = MaxPoolOptions::new([2, 2]);
        let mut skips = Vec::with_capacity(self.cfg.depth);
        let mut x = x;
        for (l, block) in self.net.enc.iter().enumerate() {
            if l > 0 {
                x = max_pool2d(x, pool.clone());
            }
            x = block.forward(x);
            if l < self.cfg.depth {
                skips.push(x.clone());
            }
        }
        for (l, block) in self.net.dec.iter().enumerate().rev() {
            let Some(skip) = skips.get(l) else { break };
            x = block.forward(Tensor::cat(vec![up2(x), skip.clone()], 1));
        }
        self.net.head.forward(x)
    }
}

impl Segmenter for UNetModel {
    fn bands(&self) -> usize {
        self.cfg.in_channels
    }

    fn classes(&self) -> usize {
        self.cfg.classes
    }

    fn multiple(&self) -> usize {
        1 << self.cfg.depth
    }

    fn scratch_bytes(&self, tile: usize) -> u64 {
        self.cfg.scratch_bytes(tile)
    }

    fn predict(&self, input: ArrayView3<'_, f32>) -> Result<Array3<f32>> {
        let (b, h, w) = input.dim();
        let m = self.multiple();
        if b != self.cfg.in_channels
            || !h.is_multiple_of(m)
            || !w.is_multiple_of(m)
            || h == 0
            || w == 0
        {
            return Err(FloRastError::InvalidInput(format!(
                "entrada {b}×{h}×{w}: se esperaban {} bandas y lados múltiplos de {m}",
                self.cfg.in_channels
            )));
        }
        let data = TensorData::new(input.iter().copied().collect::<Vec<f32>>(), [1, b, h, w]);
        let x = Tensor::<4>::from_data(data, &self.device);
        let p = self.forward(x).into_data();
        let v = p
            .try_into_vec::<f32>()
            .map_err(|e| FloRastError::internal(format!("salida de la red: {e:?}")))?;
        Array3::from_shape_vec((self.cfg.classes, h, w), v)
            .map_err(|e| FloRastError::internal(format!("forma de la salida: {e}")))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn cfg() -> UNetConfig {
        UNetConfig {
            in_channels: 3,
            classes: 2,
            base: 4,
            depth: 2,
        }
    }

    #[test]
    fn shapes_and_probabilities() {
        let m = UNetModel::new(cfg()).unwrap();
        let x = Array3::from_shape_fn((3, 8, 12), |(k, r, c)| (k + r + c) as f32 * 0.1);
        let p = m.predict(x.view()).unwrap();
        assert_eq!(p.dim(), (2, 8, 12));
        for r in 0..8 {
            for c in 0..12 {
                assert!((p[[0, r, c]] + p[[1, r, c]] - 1.0).abs() < 1e-5);
            }
        }
        assert!(m.predict(Array3::zeros((3, 6, 8)).view()).is_err());
        assert!(m.predict(Array3::zeros((2, 8, 8)).view()).is_err());
    }

    #[test]
    fn up2_repeats_pixels() {
        let d = Device::flex();
        let x = Tensor::<4>::from_data(TensorData::new(vec![1f32, 2., 3., 4.], [1, 1, 2, 2]), &d);
        let v = up2(x).into_data().try_into_vec::<f32>().unwrap();
        assert_eq!(
            v,
            vec![
                1., 1., 2., 2., 1., 1., 2., 2., 3., 3., 4., 4., 3., 3., 4., 4.
            ]
        );
    }

    #[test]
    fn rejects_bad_config() {
        let mut c = cfg();
        c.classes = 1;
        assert!(UNetModel::new(c).is_err());
        let mut c = cfg();
        c.depth = 0;
        assert!(UNetModel::new(c).is_err());
    }
}
