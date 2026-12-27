// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! ResNet (torchvision) en burn: ResNet-18/34 (bloque básico) y ResNet-50
//! (cuello de botella, v1.5: el paso 2 va en la convolución 3×3).
//!
//! Los nombres de los parámetros son los de torchvision (`conv1`, `bn1`,
//! `layer1.0.conv1`…), salvo `downsample.0` / `downsample.1`, que en Rust
//! se llaman `downsample.conv` / `downsample.bn`; [`TORCHVISION_KEYS`] los
//! traduce al cargar y [`FLORAST_KEYS`] al guardar.
//!
//! Lo usan la U-Net con encoder ResNet (segmentación) y la RetinaNet
//! (detección).

use burn::module::Module;
use burn::nn::conv::{Conv2d, Conv2dConfig};
use burn::nn::{BatchNorm, BatchNormConfig, PaddingConfig2d};
use burn::tensor::activation::relu;
use burn::tensor::module::max_pool2d;
use burn::tensor::ops::MaxPoolOptions;
use burn::tensor::{Device, Tensor};

/// Reglas (expresión regular → reemplazo) de nombres torchvision → FloRast.
pub const TORCHVISION_KEYS: [(&str, &str); 2] = [
    (r"\.downsample\.0\.", ".downsample.conv."),
    (r"\.downsample\.1\.", ".downsample.bn."),
];

/// Reglas de nombres FloRast → torchvision (para guardar).
pub const FLORAST_KEYS: [(&str, &str); 2] = [
    (r"\.downsample\.conv\.", ".downsample.0."),
    (r"\.downsample\.bn\.", ".downsample.1."),
];

fn conv(cin: usize, cout: usize, k: usize, stride: usize, device: &Device) -> Conv2d {
    let p = k / 2;
    Conv2dConfig::new([cin, cout], [k, k])
        .with_stride([stride, stride])
        .with_padding(PaddingConfig2d::Explicit(p, p, p, p))
        .with_bias(false)
        .init(device)
}

fn bn(c: usize, device: &Device) -> BatchNorm {
    BatchNormConfig::new(c).init(device)
}

/// Atajo con convolución 1×1 y BatchNorm (cuando cambia la forma).
#[derive(Module, Debug)]
pub struct Downsample {
    conv: Conv2d,
    bn: BatchNorm,
}

impl Downsample {
    fn new(cin: usize, cout: usize, stride: usize, device: &Device) -> Self {
        Self {
            conv: conv(cin, cout, 1, stride, device),
            bn: bn(cout, device),
        }
    }
    fn forward(&self, x: Tensor<4>) -> Tensor<4> {
        self.bn.forward(self.conv.forward(x))
    }
}

/// Un bloque residual.
pub trait Block: Module + Sized {
    /// Factor de canales de salida (1 en el básico, 4 en el cuello de botella).
    const EXPANSION: usize;
    /// Bloque de `cin` canales de entrada a `planes · EXPANSION` de salida.
    fn new(cin: usize, planes: usize, stride: usize, device: &Device) -> Self;
    /// Paso hacia adelante.
    fn forward(&self, x: Tensor<4>) -> Tensor<4>;
}

/// Bloque básico (ResNet-18/34).
#[derive(Module, Debug)]
pub struct BasicBlock {
    conv1: Conv2d,
    bn1: BatchNorm,
    conv2: Conv2d,
    bn2: BatchNorm,
    downsample: Option<Downsample>,
}

impl Block for BasicBlock {
    const EXPANSION: usize = 1;
    fn new(cin: usize, planes: usize, stride: usize, device: &Device) -> Self {
        Self {
            conv1: conv(cin, planes, 3, stride, device),
            bn1: bn(planes, device),
            conv2: conv(planes, planes, 3, 1, device),
            bn2: bn(planes, device),
            downsample: (stride != 1 || cin != planes)
                .then(|| Downsample::new(cin, planes, stride, device)),
        }
    }
    fn forward(&self, x: Tensor<4>) -> Tensor<4> {
        let id = match &self.downsample {
            Some(d) => d.forward(x.clone()),
            None => x.clone(),
        };
        let y = relu(self.bn1.forward(self.conv1.forward(x)));
        relu(self.bn2.forward(self.conv2.forward(y)) + id)
    }
}

/// Bloque cuello de botella (ResNet-50, v1.5).
#[derive(Module, Debug)]
pub struct Bottleneck {
    conv1: Conv2d,
    bn1: BatchNorm,
    conv2: Conv2d,
    bn2: BatchNorm,
    conv3: Conv2d,
    bn3: BatchNorm,
    downsample: Option<Downsample>,
}

impl Block for Bottleneck {
    const EXPANSION: usize = 4;
    fn new(cin: usize, planes: usize, stride: usize, device: &Device) -> Self {
        let out = planes * 4;
        Self {
            conv1: conv(cin, planes, 1, 1, device),
            bn1: bn(planes, device),
            conv2: conv(planes, planes, 3, stride, device),
            bn2: bn(planes, device),
            conv3: conv(planes, out, 1, 1, device),
            bn3: bn(out, device),
            downsample: (stride != 1 || cin != out)
                .then(|| Downsample::new(cin, out, stride, device)),
        }
    }
    fn forward(&self, x: Tensor<4>) -> Tensor<4> {
        let id = match &self.downsample {
            Some(d) => d.forward(x.clone()),
            None => x.clone(),
        };
        let y = relu(self.bn1.forward(self.conv1.forward(x)));
        let y = relu(self.bn2.forward(self.conv2.forward(y)));
        relu(self.bn3.forward(self.conv3.forward(y)) + id)
    }
}

/// ResNet sin la capa de clasificación (`avgpool` y `fc`).
#[derive(Module, Debug)]
pub struct ResNet<B> {
    conv1: Conv2d,
    bn1: BatchNorm,
    layer1: Vec<B>,
    layer2: Vec<B>,
    layer3: Vec<B>,
    layer4: Vec<B>,
}

/// Mapas de una ResNet: `c1` tras `conv1` (1/2), `c2..c5` tras cada capa
/// (1/4, 1/8, 1/16, 1/32).
pub struct Features {
    /// 1/2, 64 canales.
    pub c1: Tensor<4>,
    /// 1/4.
    pub c2: Tensor<4>,
    /// 1/8.
    pub c3: Tensor<4>,
    /// 1/16.
    pub c4: Tensor<4>,
    /// 1/32.
    pub c5: Tensor<4>,
}

impl<B: Block> ResNet<B> {
    /// ResNet con `blocks[i]` bloques en la capa `i + 1` (p. ej. `[2, 2, 2, 2]`
    /// para ResNet-18, `[3, 4, 6, 3]` para ResNet-34/50).
    pub fn new(in_channels: usize, blocks: [usize; 4], device: &Device) -> Self {
        let mut cin = 64;
        let mut layer = |planes: usize, n: usize, stride: usize| {
            let v: Vec<B> = (0..n)
                .map(|i| {
                    let b = B::new(cin, planes, if i == 0 { stride } else { 1 }, device);
                    cin = planes * B::EXPANSION;
                    b
                })
                .collect();
            v
        };
        let layer1 = layer(64, blocks[0], 1);
        let layer2 = layer(128, blocks[1], 2);
        let layer3 = layer(256, blocks[2], 2);
        let layer4 = layer(512, blocks[3], 2);
        Self {
            conv1: conv(in_channels, 64, 7, 2, device),
            bn1: bn(64, device),
            layer1,
            layer2,
            layer3,
            layer4,
        }
    }

    /// Canales de `c2..c5`.
    pub fn channels() -> [usize; 4] {
        [64, 128, 256, 512].map(|c| c * B::EXPANSION)
    }

    /// Mapas de todas las escalas.
    pub fn features(&self, x: Tensor<4>) -> Features {
        let c1 = relu(self.bn1.forward(self.conv1.forward(x)));
        let pool = MaxPoolOptions::new([3, 3])
            .with_stride([2, 2])
            .with_padding([1, 1]);
        let run = |v: &Vec<B>, x: Tensor<4>| v.iter().fold(x, |x, b| b.forward(x));
        let c2 = run(&self.layer1, max_pool2d(c1.clone(), pool));
        let c3 = run(&self.layer2, c2.clone());
        let c4 = run(&self.layer3, c3.clone());
        let c5 = run(&self.layer4, c4.clone());
        Features { c1, c2, c3, c4, c5 }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use burn::tensor::TensorData;

    #[test]
    fn shapes_and_param_counts_match_torchvision() {
        // Los pesos se sortean al usarlos: no debe mezclarse con otra prueba.
        let _rng = crate::model::rng_lock();
        let d = Device::flex();
        // burn cuenta también la media y la varianza de cada BatchNorm
        // (`RunningState`); PyTorch no (son búferes). Por eso se suma
        // 2 × (canales de BatchNorm) a la cifra de torchvision.
        let r18 = ResNet::<BasicBlock>::new(3, [2, 2, 2, 2], &d);
        // torchvision resnet18: 11 689 512 − fc (512·1000 + 1000) = 11 176 512;
        // BatchNorm: 64 + 256 + 640 + 1280 + 2560 = 4800 canales.
        assert_eq!(r18.num_params(), 11_176_512 + 2 * 4800);
        let r50 = ResNet::<Bottleneck>::new(3, [3, 4, 6, 3], &d);
        // torchvision resnet50: 25 557 032 − (2048·1000 + 1000) = 23 508 032;
        // BatchNorm: 64 + 1408 + 3584 + 10 240 + 11 264 = 26 560 canales.
        assert_eq!(r50.num_params(), 23_508_032 + 2 * 26_560);
        let x = Tensor::<4>::from_data(TensorData::zeros::<f32, _>([1, 3, 64, 96]), &d);
        let f = r18.features(x);
        assert_eq!(f.c1.dims(), [1, 64, 32, 48]);
        assert_eq!(f.c2.dims(), [1, 64, 16, 24]);
        assert_eq!(f.c5.dims(), [1, 512, 2, 3]);
        assert_eq!(ResNet::<Bottleneck>::channels(), [256, 512, 1024, 2048]);
    }
}
