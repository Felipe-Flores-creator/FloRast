// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Progreso con frecuencia limitada.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Estado del progreso de un trabajo.
#[derive(Debug, Clone, PartialEq)]
pub struct Progress {
    /// Etapa actual.
    pub stage: String,
    /// Bloques terminados (escritos).
    pub blocks_done: usize,
    /// Bloques totales.
    pub blocks_total: usize,
    /// Fracción completada en `[0, 1]`.
    pub fraction: f64,
    /// Tiempo transcurrido.
    pub elapsed: Duration,
    /// Tiempo restante estimado.
    pub eta: Option<Duration>,
}

impl Default for Progress {
    fn default() -> Self {
        Self {
            stage: "en cola".into(),
            blocks_done: 0,
            blocks_total: 0,
            fraction: 0.0,
            elapsed: Duration::ZERO,
            eta: None,
        }
    }
}

/// Callback de progreso. Se invoca desde un hilo del motor, nunca desde el
/// hilo del llamador, y como máximo una vez por intervalo configurado.
pub type ProgressFn = Arc<dyn Fn(&Progress) + Send + Sync>;

/// Lleva el progreso y lo publica (estado compartido + callback limitado).
pub(crate) struct ProgressTracker {
    start: Instant,
    last_emit: Option<Instant>,
    interval: Duration,
    callback: Option<ProgressFn>,
    shared: Arc<Mutex<Progress>>,
}

impl ProgressTracker {
    pub(crate) fn new(
        interval: Duration,
        callback: Option<ProgressFn>,
        shared: Arc<Mutex<Progress>>,
    ) -> Self {
        Self {
            start: Instant::now(),
            last_emit: None,
            interval,
            callback,
            shared,
        }
    }

    pub(crate) fn update(&mut self, stage: &str, done: usize, total: usize, force: bool) {
        let elapsed = self.start.elapsed();
        let fraction = if total == 0 {
            0.0
        } else {
            done as f64 / total as f64
        };
        let eta = (done > 0 && done < total)
            .then(|| elapsed.mul_f64((total - done) as f64 / done as f64));
        let p = Progress {
            stage: stage.to_owned(),
            blocks_done: done,
            blocks_total: total,
            fraction,
            elapsed,
            eta,
        };
        if let Ok(mut g) = self.shared.lock() {
            *g = p.clone();
        }
        let now = Instant::now();
        let due = force
            || self
                .last_emit
                .is_none_or(|t| now.duration_since(t) >= self.interval);
        if due && let Some(cb) = &self.callback {
            self.last_emit = Some(now);
            // El callback es código del usuario: si hace panic, se desactiva
            // en vez de derribar el trabajo.
            if catch_unwind(AssertUnwindSafe(|| cb(&p))).is_err() {
                self.callback = None;
            }
        }
    }
}
