// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Bloques de datos ráster en memoria.

use ndarray::Array3;

use crate::dtype::{DType, Element};
use crate::error::{FloRastError, Result};
use crate::grid::Window;

/// Datos de un bloque, con forma `(bandas, filas, columnas)`.
#[derive(Debug, Clone, PartialEq)]
pub enum BlockData {
    /// `u8`
    U8(Array3<u8>),
    /// `u16`
    U16(Array3<u16>),
    /// `i16`
    I16(Array3<i16>),
    /// `u32`
    U32(Array3<u32>),
    /// `i32`
    I32(Array3<i32>),
    /// `f32`
    F32(Array3<f32>),
    /// `f64`
    F64(Array3<f64>),
}

/// Ejecuta `$body` con `$a` ligado al `Array3<T>` concreto de un [`BlockData`].
#[macro_export]
macro_rules! with_block {
    ($data:expr, $a:ident => $body:expr) => {
        match $data {
            $crate::block::BlockData::U8($a) => $body,
            $crate::block::BlockData::U16($a) => $body,
            $crate::block::BlockData::I16($a) => $body,
            $crate::block::BlockData::U32($a) => $body,
            $crate::block::BlockData::I32($a) => $body,
            $crate::block::BlockData::F32($a) => $body,
            $crate::block::BlockData::F64($a) => $body,
        }
    };
}

impl BlockData {
    /// Reserva un bloque lleno de `fill` sin abortar si falta memoria.
    pub fn try_filled<T: Element>(bands: usize, rows: usize, cols: usize, fill: T) -> Result<Self> {
        let n = bands
            .checked_mul(rows)
            .and_then(|v| v.checked_mul(cols))
            .ok_or_else(|| FloRastError::InvalidInput("bloque demasiado grande".into()))?;
        let mut v: Vec<T> = Vec::new();
        v.try_reserve_exact(n)
            .map_err(|_| FloRastError::OutOfMemory {
                needed: (n * std::mem::size_of::<T>()) as u64,
                context: format!(
                    "un bloque de {bands}×{rows}×{cols} ({} bytes): el sistema no pudo reservarlos",
                    n * std::mem::size_of::<T>()
                ),
            })?;
        v.resize(n, fill);
        let a = Array3::from_shape_vec((bands, rows, cols), v)
            .map_err(|e| FloRastError::internal(format!("forma de bloque: {e}")))?;
        Ok(T::wrap(a))
    }

    /// Tipo de dato.
    pub fn dtype(&self) -> DType {
        match self {
            Self::U8(_) => DType::U8,
            Self::U16(_) => DType::U16,
            Self::I16(_) => DType::I16,
            Self::U32(_) => DType::U32,
            Self::I32(_) => DType::I32,
            Self::F32(_) => DType::F32,
            Self::F64(_) => DType::F64,
        }
    }

    /// `(bandas, filas, columnas)`.
    pub fn dim(&self) -> (usize, usize, usize) {
        with_block!(self, a => a.dim())
    }

    /// Tamaño en bytes de los datos.
    pub fn byte_len(&self) -> usize {
        let (b, r, c) = self.dim();
        b * r * c * self.dtype().size_bytes()
    }

    /// Copia una banda convertida a `f64` (fila-mayor).
    pub fn band_to_f64(&self, band: usize) -> Result<ndarray::Array2<f64>> {
        let (bands, _, _) = self.dim();
        if band >= bands {
            return Err(FloRastError::InvalidInput(format!(
                "banda {band} fuera de rango (hay {bands})"
            )));
        }
        Ok(with_block!(self, a => a.index_axis(ndarray::Axis(0), band).mapv(Element::to_f64)))
    }
}

/// Un bloque con su ubicación en el ráster.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    /// Ventana que cubre.
    pub window: Window,
    /// Datos.
    pub data: BlockData,
}

impl Block {
    /// Comprueba que la forma de los datos coincide con la ventana.
    pub fn check_shape(&self, bands: usize) -> Result<()> {
        let (b, r, c) = self.data.dim();
        if (b, r, c) != (bands, self.window.height, self.window.width) {
            return Err(FloRastError::internal(format!(
                "bloque con forma {b}×{r}×{c}, se esperaba {bands}×{}×{}",
                self.window.height, self.window.width
            )));
        }
        Ok(())
    }
}
