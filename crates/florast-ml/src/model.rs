// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Modelo de segmentación genérico: una red burn ([`SegNet`]) con su forma
//! y su dispositivo. Carga y guarda safetensors con nombres de PyTorch,
//! infiere ([`Segmenter`]) y se entrena con [`crate::train`].

use std::fmt::Debug;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use burn::module::{Module, ModuleVisitor, Param};
use burn::store::{BurnToPyTorchAdapter, ModuleSnapshot, PyTorchToBurnAdapter, SafetensorsStore};
use burn::tensor::activation::softmax;
use burn::tensor::{Device, Tensor, TensorData};
use florast_core::{FloRastError, Result};
use ndarray::{Array3, ArrayView3};

use crate::modelfile::ModelInfo;
use crate::segment::Segmenter;

/// burn sortea los pesos con un generador único del proceso y lo hace recién
/// al usarlos. Quien siembre, o pueda gastar números de ese generador, toma
/// este candado: así dos trabajos a la vez no se mezclan los sorteos.
pub(crate) fn rng_lock() -> MutexGuard<'static, ()> {
    static RNG: Mutex<()> = Mutex::new(());
    RNG.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Sortea ahora los pesos que burn dejó para el primer uso.
pub(crate) fn draw_weights<M: Module>(net: &M) {
    struct Draw;
    impl ModuleVisitor for Draw {
        fn visit_float<const D: usize>(&mut self, param: &Param<Tensor<D>>) {
            let _ = param.val();
        }
    }
    net.visit(&mut Draw);
}

/// Una arquitectura de segmentación.
pub trait SegNet: Module + Debug + Send + Sync + 'static {
    /// Forma de la red.
    type Config: Copy + Debug + Send + Sync + 'static;
    /// Red con pesos aleatorios.
    fn build(cfg: &Self::Config, device: &Device) -> Result<Self>;
    /// Salida antes del softmax, `[n, clases, h, w]`.
    fn logits(&self, cfg: &Self::Config, x: Tensor<4>) -> Tensor<4>;
    /// Bandas de entrada.
    fn in_channels(cfg: &Self::Config) -> usize;
    /// Clases.
    fn classes(cfg: &Self::Config) -> usize;
    /// El lado de la tesela debe ser múltiplo de este número.
    fn multiple(cfg: &Self::Config) -> usize;
    /// Cota de memoria de trabajo para inferir una tesela de `t × t`.
    fn scratch_bytes(cfg: &Self::Config, t: usize) -> u64;
    /// Reglas de nombres archivo → red al cargar.
    fn load_keys() -> &'static [(&'static str, &'static str)] {
        &[]
    }
    /// Reglas de nombres red → archivo al guardar.
    fn save_keys() -> &'static [(&'static str, &'static str)] {
        &[]
    }
}

/// Modelo listo para inferir o entrenar.
#[derive(Debug)]
pub struct SegModel<N: SegNet> {
    net: N,
    cfg: N::Config,
    device: Device,
}

impl<N: SegNet> SegModel<N> {
    /// Red con pesos aleatorios en CPU.
    pub fn new(cfg: N::Config) -> Result<Self> {
        Self::on_device(cfg, Device::flex())
    }

    /// Red con pesos aleatorios en `device` (p. ej. `Device::flex().autodiff()`
    /// para entrenar).
    pub fn on_device(cfg: N::Config, device: Device) -> Result<Self> {
        let _rng = rng_lock();
        let m = Self::lazy(cfg, device)?;
        draw_weights(&m.net);
        Ok(m)
    }

    /// Red con los pesos sin sortear todavía: solo para quien los sortee o
    /// los reemplace enseguida bajo [`rng_lock`].
    fn lazy(cfg: N::Config, device: Device) -> Result<Self> {
        Ok(Self {
            net: N::build(&cfg, &device)?,
            cfg,
            device,
        })
    }

    /// Como [`SegModel::on_device`], con pesos que dependen solo de `seed`.
    pub fn seeded(cfg: N::Config, device: Device, seed: u64) -> Result<Self> {
        let _rng = rng_lock();
        device.seed(seed);
        let m = Self::lazy(cfg, device)?;
        draw_weights(&m.net);
        Ok(m)
    }

    /// Carga un safetensors escrito por PyTorch (`state_dict()`) o por
    /// [`SegModel::save_safetensors`]. Falta de un solo tensor = error.
    pub fn load_safetensors(cfg: N::Config, path: impl AsRef<Path>) -> Result<Self> {
        let mut m = Self::lazy(cfg, Device::flex())?;
        m.load_weights(path, None)?;
        Ok(m)
    }

    /// Reemplaza pesos con los de `path`. Con `only = Some(prefijo)` basta con
    /// que estén los tensores que empiezan con ese prefijo (p. ej.
    /// `"encoder."` para cargar solo un encoder preentrenado); el resto queda
    /// como estaba.
    pub fn load_weights(&mut self, path: impl AsRef<Path>, only: Option<&str>) -> Result<()> {
        let path = path.as_ref();
        let mut store = SafetensorsStore::from_file(path.to_path_buf())
            .with_from_adapter(PyTorchToBurnAdapter)
            .allow_partial(true);
        for (a, b) in N::load_keys() {
            store = store.with_key_remapping(*a, *b);
        }
        let _rng = rng_lock();
        let r = self
            .net
            .load_from(&mut store)
            .map_err(|e| FloRastError::InvalidInput(format!("pesos '{}': {e}", path.display())))?;
        let missing: Vec<&String> = r
            .missing
            .iter()
            .map(|m| &m.0)
            .filter(|k| only.is_none_or(|p| k.starts_with(p)))
            .collect();
        let loaded = r
            .applied
            .iter()
            .filter(|k| only.is_none_or(|p| k.starts_with(p)))
            .count();
        if !missing.is_empty() || !r.errors.is_empty() || loaded == 0 {
            return Err(FloRastError::InvalidInput(format!(
                "pesos '{}' no calzan con {:?}: faltan {missing:?}; errores {:?}; cargados {loaded}",
                path.display(),
                self.cfg,
                r.errors
            )));
        }
        Ok(())
    }

    /// Guarda pesos (nombres de PyTorch) y metadatos `info`.
    pub fn save_safetensors(&self, path: impl AsRef<Path>, info: &ModelInfo) -> Result<()> {
        let path = path.as_ref();
        let meta = serde_json::to_string(info)
            .map_err(|e| FloRastError::internal(format!("metadatos: {e}")))?;
        // A un temporal y luego se renombra: un corte no deja un modelo roto.
        let tmp = path.with_extension("safetensors.tmp");
        let mut store = SafetensorsStore::from_file(tmp.clone())
            .with_to_adapter(BurnToPyTorchAdapter)
            .metadata("florast", meta);
        for (a, b) in N::save_keys() {
            store = store.with_key_remapping(*a, *b);
        }
        self.net.valid().save_into(&mut store).map_err(|e| {
            FloRastError::InvalidInput(format!("guardar '{}': {e}", path.display()))
        })?;
        std::fs::rename(&tmp, path).map_err(|e| FloRastError::io(path, e))
    }

    /// Red interna.
    pub(crate) fn net(&self) -> &N {
        &self.net
    }

    /// Reemplaza la red interna (tras un paso del optimizador).
    pub(crate) fn set_net(&mut self, net: N) {
        self.net = net;
    }

    /// Dispositivo.
    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Copia lista para inferir (sin autodiff ni modo entrenamiento).
    pub fn to_inference(&self) -> Self {
        Self {
            net: self.net.valid(),
            cfg: self.cfg,
            device: Device::flex(),
        }
    }

    /// Parámetros entrenables.
    pub fn num_params(&self) -> usize {
        self.net.num_params()
    }

    /// Forma de la red.
    pub fn config(&self) -> N::Config {
        self.cfg
    }

    /// Salida antes del softmax.
    pub fn logits(&self, x: Tensor<4>) -> Tensor<4> {
        self.net.logits(&self.cfg, x)
    }

    /// Probabilidades `[n, clases, h, w]`.
    pub fn forward(&self, x: Tensor<4>) -> Tensor<4> {
        softmax(self.logits(x), 1)
    }
}

impl<N: SegNet> Segmenter for SegModel<N> {
    fn bands(&self) -> usize {
        N::in_channels(&self.cfg)
    }

    fn classes(&self) -> usize {
        N::classes(&self.cfg)
    }

    fn multiple(&self) -> usize {
        N::multiple(&self.cfg)
    }

    fn scratch_bytes(&self, tile: usize) -> u64 {
        N::scratch_bytes(&self.cfg, tile)
    }

    fn predict(&self, input: ArrayView3<'_, f32>) -> Result<Array3<f32>> {
        let (b, h, w) = input.dim();
        let m = self.multiple();
        if b != self.bands() || h == 0 || w == 0 || !h.is_multiple_of(m) || !w.is_multiple_of(m) {
            return Err(FloRastError::InvalidInput(format!(
                "entrada {b}×{h}×{w}: se esperaban {} bandas y lados múltiplos de {m}",
                self.bands()
            )));
        }
        let data = TensorData::new(input.iter().copied().collect::<Vec<f32>>(), [1, b, h, w]);
        let x = Tensor::<4>::from_data(data, &self.device);
        let v = self
            .forward(x)
            .into_data()
            .try_into_vec::<f32>()
            .map_err(|e| FloRastError::internal(format!("salida de la red: {e:?}")))?;
        Array3::from_shape_vec((self.classes(), h, w), v)
            .map_err(|e| FloRastError::internal(format!("forma de la salida: {e}")))
    }
}
