// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Token de cancelación compartido por todas las etapas.

use tokio_util::sync::{CancellationToken, WaitForCancellationFuture};

use crate::error::{FloRastError, Result};

/// Token de cancelación. Clonarlo comparte el mismo estado.
///
/// `is_cancelled` es una lectura atómica: barata para consultarla dentro de
/// bucles de cálculo.
#[derive(Debug, Clone, Default)]
pub struct CancelToken(CancellationToken);

impl CancelToken {
    /// Token nuevo, no cancelado.
    pub fn new() -> Self {
        Self::default()
    }

    /// Solicita la cancelación.
    pub fn cancel(&self) {
        self.0.cancel();
    }

    /// `true` si se solicitó la cancelación.
    #[inline]
    pub fn is_cancelled(&self) -> bool {
        self.0.is_cancelled()
    }

    /// `Err(Cancelled)` si se solicitó la cancelación.
    #[inline]
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            Err(FloRastError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Futuro que se completa al cancelar.
    pub fn cancelled(&self) -> WaitForCancellationFuture<'_> {
        self.0.cancelled()
    }

    /// Token hijo: se cancela si se cancela el padre, pero no al revés.
    pub fn child(&self) -> Self {
        Self(self.0.child_token())
    }
}
