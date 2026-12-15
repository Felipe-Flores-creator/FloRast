//! Acceso al pool de cómputo desde código asíncrono.
//!
//! Una tarea de E/S (tokio) que necesita cálculo (p. ej. descomprimir una
//! tesela) lo envía al pool rayon y espera el resultado sin bloquear el
//! runtime: `rayon → tokio` por un canal `oneshot` (ver `docs/DESIGN.md` §5.4).

use std::sync::Arc;

use futures::channel::oneshot;

use crate::error::{FloRastError, Result};
use crate::panic::catch;

/// Pool de cómputo del motor (o ejecución en el mismo hilo, para
/// herramientas sin motor).
#[derive(Clone)]
pub struct ComputePool(Option<Arc<rayon::ThreadPool>>);

impl std::fmt::Debug for ComputePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Some(p) => write!(f, "ComputePool({} hilos)", p.current_num_threads()),
            None => f.write_str("ComputePool(en línea)"),
        }
    }
}

impl ComputePool {
    pub(crate) fn new(pool: Arc<rayon::ThreadPool>) -> Self {
        Self(Some(pool))
    }

    /// Ejecuta en el hilo que espera el resultado. Solo para herramientas y
    /// pruebas: bloquea el hilo que hace `await`.
    pub fn inline() -> Self {
        Self(None)
    }

    /// Ejecuta `f` en el pool y devuelve un futuro con su resultado. Un panic
    /// en `f` se convierte en [`FloRastError::Internal`].
    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        match &self.0 {
            None => catch(f),
            Some(pool) => {
                let (tx, rx) = oneshot::channel();
                pool.spawn(move || {
                    let _ = tx.send(catch(f));
                });
                rx.await
                    .map_err(|_| FloRastError::internal("el pool de cómputo descartó una tarea"))?
            }
        }
    }
}
