// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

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

use burn::module::Module;
use burn::nn::conv::{Conv2d, Conv2dConfig};
use burn::nn::{BatchNorm, BatchNormConfig, PaddingConfig2d};
use burn::tensor::activation::relu;
use burn::tensor::module::max_pool2d;
use burn::tensor::ops::MaxPoolOptions;
use burn::tensor::{Device, Tensor};
use florast_core::{FloRastError, Result};

use crate::model::{SegModel, SegNet};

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
    pub(crate) fn new(cin: usize, cout: usize, device: &Device) -> Self {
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

    pub(crate) fn forward(&self, x: Tensor<4>) -> Tensor<4> {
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
pub(crate) fn up2(x: Tensor<4>) -> Tensor<4> {
    let [b, c, h, w] = x.dims();
    x.reshape([b, c, h, 1, w, 1])
        .expand([b, c, h, 2, w, 2])
        .reshape([b, c, 2 * h, 2 * w])
}

/// U-Net simple lista para inferir o entrenar.
pub type UNetModel = SegModel<UNet>;

impl SegNet for UNet {
    type Config = UNetConfig;

    fn build(cfg: &UNetConfig, device: &Device) -> Result<Self> {
        cfg.check()?;
        let enc = (0..=cfg.depth)
            .map(|l| {
                let cin = if l == 0 {
                    cfg.in_channels
                } else {
                    cfg.ch(l - 1)
                };
                DoubleConv::new(cin, cfg.ch(l), device)
            })
            .collect();
        let dec = (0..cfg.depth)
            .map(|l| DoubleConv::new(cfg.ch(l + 1) + cfg.ch(l), cfg.ch(l), device))
            .collect();
        let head = Conv2dConfig::new([cfg.base, cfg.classes], [1, 1]).init(device);
        Ok(UNet { enc, dec, head })
    }

    fn logits(&self, cfg: &UNetConfig, x: Tensor<4>) -> Tensor<4> {
        let pool = MaxPoolOptions::new([2, 2]);
        let mut skips = Vec::with_capacity(cfg.depth);
        let mut x = x;
        for (l, block) in self.enc.iter().enumerate() {
            if l > 0 {
                x = max_pool2d(x, pool.clone());
            }
            x = block.forward(x);
            if l < cfg.depth {
                skips.push(x.clone());
            }
        }
        for (l, block) in self.dec.iter().enumerate().rev() {
            let Some(skip) = skips.get(l) else { break };
            x = block.forward(Tensor::cat(vec![up2(x), skip.clone()], 1));
        }
        self.head.forward(x)
    }

    fn in_channels(cfg: &UNetConfig) -> usize {
        cfg.in_channels
    }

    fn classes(cfg: &UNetConfig) -> usize {
        cfg.classes
    }

    fn multiple(cfg: &UNetConfig) -> usize {
        1 << cfg.depth
    }

    fn scratch_bytes(cfg: &UNetConfig, t: usize) -> u64 {
        cfg.scratch_bytes(t)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::segment::Segmenter;
    use burn::tensor::TensorData;
    use ndarray::Array3;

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
