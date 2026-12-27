// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Captura de panics en las fronteras del motor.
//!
//! Requiere `panic = "unwind"` (configurado en el workspace). Un panic nunca
//! debe cruzar una frontera FFI ni terminar el proceso anfitrión.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

use crate::error::{FloRastError, Result};

/// Extrae el mensaje de un payload de panic.
pub fn panic_message(payload: &(dyn Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "panic sin mensaje".to_owned()
    }
}

/// Ejecuta `f` y convierte un panic en [`FloRastError::Internal`].
pub fn catch<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => Err(FloRastError::Internal {
            message: format!("panic: {}", panic_message(&*p)),
        }),
    }
}
