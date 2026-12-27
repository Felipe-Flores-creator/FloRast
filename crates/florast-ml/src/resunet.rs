// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! U-Net con encoder ResNet-18 o ResNet-34 (como `segmentation_models_pytorch`,
//! pero con la ampliación exacta por repetición 2×2 de `unet.rs`).
//!
//! El encoder se llama `encoder` y tiene los nombres de torchvision, así que
//! se pueden cargar los pesos preentrenados en ImageNet de
//! `torchvision.models.resnet18/34` (licencia BSD-3-Clause) y entrenar solo
//! con pocas imágenes etiquetadas. Decodificador (`dec.0..4`):
//!
//! | `dec` | entrada | salida | escala |
//! |---|---|---|---|
//! | 0 | ↑c5 + c4 | 256 | 1/16 |
//! | 1 | ↑ + c3 | 128 | 1/8 |
//! | 2 | ↑ + c2 | 64 | 1/4 |
//! | 3 | ↑ + c1 | 64 | 1/2 |
//! | 4 | ↑ | 32 | 1 |
//!
//! y `head` (1×1) a las clases. La tesela debe ser múltiplo de 32.

use burn::module::Module;
use burn::nn::conv::{Conv2d, Conv2dConfig};
use burn::tensor::{Device, Tensor};
use florast_core::{FloRastError, Result};

use crate::model::{SegModel, SegNet};
use crate::resnet::{BasicBlock, FLORAST_KEYS, ResNet, TORCHVISION_KEYS};
use crate::unet::{DoubleConv, up2};

/// Forma de la U-Net con encoder ResNet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResUNetConfig {
    /// Bandas de entrada (3 para usar el encoder preentrenado).
    pub in_channels: usize,
    /// Clases (2 o más).
    pub classes: usize,
    /// 18 o 34.
    pub resnet: usize,
}

impl ResUNetConfig {
    fn blocks(&self) -> Result<[usize; 4]> {
        match self.resnet {
            18 => Ok([2, 2, 2, 2]),
            34 => Ok([3, 4, 6, 3]),
            r => Err(FloRastError::InvalidInput(format!(
                "encoder ResNet-{r} no soportado (18 o 34)"
            ))),
        }
    }
}

/// U-Net con encoder ResNet.
#[derive(Module, Debug)]
pub struct ResUNet {
    encoder: ResNet<BasicBlock>,
    dec: Vec<DoubleConv>,
    head: Conv2d,
}

/// U-Net con encoder ResNet lista para inferir o entrenar.
pub type ResUNetModel = SegModel<ResUNet>;

const DEC: [(usize, usize); 5] = [(512 + 256, 256), (256 + 128, 128), (128 + 64, 64), (64 + 64, 64), (64, 32)];

impl SegNet for ResUNet {
    type Config = ResUNetConfig;

    fn build(cfg: &ResUNetConfig, device: &Device) -> Result<Self> {
        let blocks = cfg.blocks()?;
        if cfg.in_channels == 0 || cfg.classes < 2 {
            return Err(FloRastError::InvalidInput(format!(
                "U-Net ResNet inválida: {cfg:?} (bandas ≥ 1, clases ≥ 2)"
            )));
        }
        Ok(Self {
            encoder: ResNet::new(cfg.in_channels, blocks, device),
            dec: DEC
                .iter()
                .map(|&(i, o)| DoubleConv::new(i, o, device))
                .collect(),
            head: Conv2dConfig::new([32, cfg.classes], [1, 1]).init(device),
        })
    }

    fn logits(&self, _cfg: &ResUNetConfig, x: Tensor<4>) -> Tensor<4> {
        let f = self.encoder.features(x);
        let skips = [f.c4, f.c3, f.c2, f.c1];
        let mut y = f.c5;
        for (k, block) in self.dec.iter().enumerate() {
            y = match skips.get(k) {
                Some(s) => block.forward(Tensor::cat(vec![up2(y), s.clone()], 1)),
                None => block.forward(up2(y)),
            };
        }
        self.head.forward(y)
    }

    fn in_channels(cfg: &ResUNetConfig) -> usize {
        cfg.in_channels
    }

    fn classes(cfg: &ResUNetConfig) -> usize {
        cfg.classes
    }

    fn multiple(_: &ResUNetConfig) -> usize {
        32
    }

    fn scratch_bytes(cfg: &ResUNetConfig, t: usize) -> u64 {
        // Mapas por escala (canales × lado²) del encoder y del decodificador.
        let px = |s: usize| ((t / s) * (t / s)) as u64;
        let enc = 64 * px(2) + 64 * px(4) + 128 * px(8) + 256 * px(16) + 512 * px(32);
        let dec = 256 * px(16) + 128 * px(8) + 64 * px(4) + 64 * px(2) + 32 * px(1);
        let io = (cfg.in_channels + 2 * cfg.classes) as u64 * px(1);
        // Mismo factor que la U-Net simple (sin medir todavía).
        (10 * (enc + dec) + io) * 4
    }

    fn load_keys() -> &'static [(&'static str, &'static str)] {
        &TORCHVISION_KEYS
    }

    fn save_keys() -> &'static [(&'static str, &'static str)] {
        &FLORAST_KEYS
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::segment::Segmenter;
    use ndarray::Array3;

    #[test]
    fn shapes() {
        let m = ResUNetModel::new(ResUNetConfig {
            in_channels: 3,
            classes: 2,
            resnet: 18,
        })
        .unwrap();
        let p = m.predict(Array3::zeros((3, 64, 96)).view()).unwrap();
        assert_eq!(p.dim(), (2, 64, 96));
        assert!(m.predict(Array3::zeros((3, 48, 64)).view()).is_err());
        assert!(
            ResUNetModel::new(ResUNetConfig {
                in_channels: 3,
                classes: 2,
                resnet: 50
            })
            .is_err()
        );
    }
}
