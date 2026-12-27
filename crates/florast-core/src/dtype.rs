// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Tipos de dato de píxel soportados.

use ndarray::{Array3, ArrayView3, ArrayViewMut3};

use crate::block::BlockData;

/// Tipo de dato de un píxel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DType {
    /// Entero sin signo de 8 bits.
    U8,
    /// Entero sin signo de 16 bits.
    U16,
    /// Entero con signo de 16 bits.
    I16,
    /// Entero sin signo de 32 bits.
    U32,
    /// Entero con signo de 32 bits.
    I32,
    /// Flotante de 32 bits.
    F32,
    /// Flotante de 64 bits.
    F64,
}

impl DType {
    /// Bytes por muestra.
    pub fn size_bytes(self) -> usize {
        match self {
            Self::U8 => 1,
            Self::U16 | Self::I16 => 2,
            Self::U32 | Self::I32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    /// `true` para tipos flotantes.
    pub fn is_float(self) -> bool {
        matches!(self, Self::F32 | Self::F64)
    }

    /// `true` para enteros con signo.
    pub fn is_signed_int(self) -> bool {
        matches!(self, Self::I16 | Self::I32)
    }
}

/// Tipo de elemento ráster nativo de Rust.
pub trait Element: Copy + Send + Sync + Default + PartialEq + std::fmt::Debug + 'static {
    /// `DType` correspondiente.
    const DTYPE: DType;
    /// Conversión a `f64` (exacta para todos los tipos soportados salvo `u32`/`i32` grandes, que también son exactos).
    fn to_f64(self) -> f64;
    /// Conversión desde `f64` con saturación (`as`).
    fn from_f64(v: f64) -> Self;
    /// Escribe el valor en little-endian.
    fn write_le(self, out: &mut Vec<u8>);
    /// Resta envolvente (para el predictor horizontal de TIFF).
    fn wrapping_sub(self, other: Self) -> Self;
    /// Envuelve un arreglo en [`BlockData`].
    fn wrap(a: Array3<Self>) -> BlockData;
    /// Vista tipada de un [`BlockData`], si el tipo coincide.
    fn view(b: &BlockData) -> Option<ArrayView3<'_, Self>>;
    /// Vista mutable tipada de un [`BlockData`], si el tipo coincide.
    fn view_mut(b: &mut BlockData) -> Option<ArrayViewMut3<'_, Self>>;
}

macro_rules! impl_element {
    ($t:ty, $dt:ident, $sub:expr) => {
        impl Element for $t {
            const DTYPE: DType = DType::$dt;
            #[inline]
            fn to_f64(self) -> f64 {
                self as f64
            }
            #[inline]
            fn from_f64(v: f64) -> Self {
                v as $t
            }
            #[inline]
            fn write_le(self, out: &mut Vec<u8>) {
                out.extend_from_slice(&self.to_le_bytes());
            }
            #[inline]
            fn wrapping_sub(self, other: Self) -> Self {
                let f: fn($t, $t) -> $t = $sub;
                f(self, other)
            }
            fn wrap(a: Array3<Self>) -> BlockData {
                BlockData::$dt(a)
            }
            fn view(b: &BlockData) -> Option<ArrayView3<'_, Self>> {
                match b {
                    BlockData::$dt(a) => Some(a.view()),
                    _ => None,
                }
            }
            fn view_mut(b: &mut BlockData) -> Option<ArrayViewMut3<'_, Self>> {
                match b {
                    BlockData::$dt(a) => Some(a.view_mut()),
                    _ => None,
                }
            }
        }
    };
}

impl_element!(u8, U8, |a, b| a.wrapping_sub(b));
impl_element!(u16, U16, |a, b| a.wrapping_sub(b));
impl_element!(i16, I16, |a, b| a.wrapping_sub(b));
impl_element!(u32, U32, |a, b| a.wrapping_sub(b));
impl_element!(i32, I32, |a, b| a.wrapping_sub(b));
impl_element!(f32, F32, |a, b| a - b);
impl_element!(f64, F64, |a, b| a - b);
