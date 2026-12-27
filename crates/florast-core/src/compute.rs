// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Acceso al pool de cómputo desde código asíncrono.
//!
//! Una tarea de E/S (tokio) que necesita cálculo (p. ej. descomprimir una
//! tesela) lo envía al pool rayon y espera el resultado sin bloquear el
//! runtime: `rayon → tokio` por un canal `oneshot` (ver `docs/DESIGN.md` §5.4).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::{Duration, Instant};

use futures::channel::oneshot;

use crate::error::{FloRastError, Result};
use crate::panic::catch;

/// Pool de cómputo del motor (o ejecución en el mismo hilo, para
/// herramientas sin motor).
#[derive(Clone)]
pub struct ComputePool {
    pool: Option<Arc<rayon::ThreadPool>>,
    /// Tareas en el pool cuyo resultado ya nadie espera.
    abandoned: Arc<AtomicIsize>,
}

/// Quien espera una tarea. Si se suelta antes de que la tarea termine, la
/// tarea queda contada como abandonada hasta que termine.
struct Waiter {
    /// `true` cuando ya terminó uno de los dos lados (tarea o espera).
    settled: Arc<AtomicBool>,
    abandoned: Arc<AtomicIsize>,
}

impl Drop for Waiter {
    fn drop(&mut self) {
        if !self.settled.swap(true, Ordering::AcqRel) {
            self.abandoned.fetch_add(1, Ordering::AcqRel);
        }
    }
}

impl std::fmt::Debug for ComputePool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.pool {
            Some(p) => write!(f, "ComputePool({} hilos)", p.current_num_threads()),
            None => f.write_str("ComputePool(en línea)"),
        }
    }
}

impl ComputePool {
    pub(crate) fn new(pool: Arc<rayon::ThreadPool>) -> Self {
        Self {
            pool: Some(pool),
            abandoned: Arc::default(),
        }
    }

    /// Ejecuta en el hilo que espera el resultado. Solo para herramientas y
    /// pruebas: bloquea el hilo que hace `await`.
    pub fn inline() -> Self {
        Self {
            pool: None,
            abandoned: Arc::default(),
        }
    }

    /// Ejecuta `f` en el pool y devuelve un futuro con su resultado. Un panic
    /// en `f` se convierte en [`FloRastError::Internal`].
    ///
    /// Si el futuro se suelta antes de tiempo, `f` no se ejecuta (cuando aún
    /// no empezó) o su resultado se descarta; ver [`ComputePool::wait_abandoned`].
    pub async fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> Result<T> + Send + 'static,
    ) -> Result<T> {
        match &self.pool {
            None => catch(f),
            Some(pool) => {
                let (tx, rx) = oneshot::channel();
                let settled = Arc::new(AtomicBool::new(false));
                let _waiter = Waiter {
                    settled: Arc::clone(&settled),
                    abandoned: Arc::clone(&self.abandoned),
                };
                let abandoned = Arc::clone(&self.abandoned);
                pool.spawn(move || {
                    if tx.is_canceled() {
                        drop(f);
                    } else {
                        let _ = tx.send(catch(f));
                    }
                    // Lo que retenía `f` (reservas de memoria) ya se soltó.
                    if settled.swap(true, Ordering::AcqRel) {
                        abandoned.fetch_sub(1, Ordering::AcqRel);
                    }
                });
                rx.await
                    .map_err(|_| FloRastError::internal("el pool de cómputo descartó una tarea"))?
            }
        }
    }

    /// Espera, hasta `deadline`, a que terminen las tareas abandonadas: su
    /// memoria vuelve al presupuesto recién entonces.
    pub(crate) fn wait_abandoned(&self, deadline: Instant) {
        while self.abandoned.load(Ordering::Acquire) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::MemoryBudget;
    use futures::FutureExt;

    #[test]
    fn abandoned_tasks_return_their_memory() {
        let Ok(threads) = rayon::ThreadPoolBuilder::new().num_threads(1).build() else {
            unreachable!("un pool de un hilo siempre se puede crear");
        };
        let pool = ComputePool::new(Arc::new(threads));
        let budget = MemoryBudget::new(100);
        let ran = Arc::new(AtomicIsize::new(0));
        let mut waits = Vec::new();
        // La primera corre; la segunda queda en la cola del único hilo.
        for _ in 0..2 {
            let (r, ran) = (budget.try_reserve(40), Arc::clone(&ran));
            let mut f = Box::pin(pool.run(move || {
                std::thread::sleep(Duration::from_millis(100));
                ran.fetch_add(1, Ordering::AcqRel);
                drop(r);
                Ok(())
            }));
            assert!(f.as_mut().now_or_never().is_none());
            waits.push(f);
        }
        std::thread::sleep(Duration::from_millis(30));
        drop(waits);
        assert_eq!(budget.used(), 80);
        pool.wait_abandoned(Instant::now() + Duration::from_secs(5));
        assert_eq!(budget.used(), 0);
        assert_eq!(
            ran.load(Ordering::Acquire),
            1,
            "la abandonada en cola no debe correr"
        );
        // Una tarea esperada hasta el final no cuenta como abandonada.
        assert!(futures::executor::block_on(pool.run(|| Ok(()))).is_ok());
        pool.wait_abandoned(Instant::now() + Duration::from_secs(5));
        assert_eq!(pool.abandoned.load(Ordering::Acquire), 0);
    }
}
