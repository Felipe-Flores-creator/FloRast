// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Presupuesto de memoria global (ver `docs/DESIGN.md` §6).
//!
//! Todo buffer grande del motor se cubre con una [`Reservation`] obtenida de
//! un [`MemoryBudget`] **antes** de reservarlo. La reserva se libera al
//! soltarse, así que lo reservado nunca es menor que lo vivo. El coordinador
//! no lanza un bloque hasta tener su reserva: eso es el backpressure.
//!
//! Lo que el motor no controla (estructuras de tokio/hyper, metadatos de los
//! archivos, pilas de hilos) queda fuera del presupuesto y se mide como margen
//! en la prueba de memoria (`docs/STABILITY.md`).

use std::sync::{Arc, Mutex, MutexGuard, Weak};

use crate::error::{FloRastError, Result};

const MIB: u64 = 1024 * 1024;

/// Fracción de la memoria disponible que usa [`MemoryLimit::Auto`].
pub const AUTO_FRACTION: f64 = 0.5;
/// Mínimo de [`MemoryLimit::Auto`] aunque el sistema informe menos.
pub const AUTO_FLOOR: u64 = 64 * MIB;

/// Límite de memoria del motor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemoryLimit {
    /// `AUTO_FRACTION` × memoria disponible al crear el motor (la menor entre
    /// la del sistema y la que deja el límite de cgroup, si existe), con un
    /// mínimo de `AUTO_FLOOR`.
    #[default]
    Auto,
    /// Límite fijo en bytes.
    Bytes(u64),
}

/// Memoria del sistema vista por el proceso.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemMemory {
    /// Memoria física total.
    pub total: u64,
    /// Memoria disponible para nuevas asignaciones.
    pub available: u64,
    /// Si el proceso está en un cgroup con límite (Linux): memoria que aún
    /// puede usar antes del límite.
    pub cgroup_free: Option<u64>,
}

impl SystemMemory {
    /// Consulta el sistema operativo.
    pub fn query() -> Result<Self> {
        let mut sys = sysinfo::System::new().map_err(|e| FloRastError::Unsupported {
            what: format!("no se pudo consultar la memoria del sistema ({e})"),
            suggestion: "Indique un límite de memoria explícito (MemoryLimit::Bytes).".into(),
        })?;
        sys.refresh_memory();
        let cgroup_free = sys.cgroup_limits().map(|c| c.free_memory);
        Ok(Self {
            total: sys.total_memory(),
            available: sys.available_memory(),
            cgroup_free,
        })
    }

    /// Límite que corresponde a [`MemoryLimit::Auto`].
    pub fn auto_limit(&self) -> u64 {
        let avail = match self.cgroup_free {
            Some(c) => self.available.min(c),
            None => self.available,
        };
        ((avail as f64 * AUTO_FRACTION) as u64).max(AUTO_FLOOR)
    }
}

impl MemoryLimit {
    /// Resuelve el límite a bytes.
    pub fn resolve(self) -> Result<u64> {
        match self {
            Self::Bytes(0) => Err(FloRastError::InvalidInput(
                "el límite de memoria debe ser mayor que 0".into(),
            )),
            Self::Bytes(n) => Ok(n),
            Self::Auto => Ok(SystemMemory::query()?.auto_limit()),
        }
    }
}

/// Algo que retiene memoria prescindible (p. ej. una caché) y puede soltarla
/// cuando el presupuesto la necesita.
pub trait Reclaim: Send + Sync {
    /// Intenta liberar al menos `wanted` bytes. La memoria vuelve al
    /// presupuesto cuando se sueltan las reservas correspondientes.
    fn reclaim(&self, wanted: u64);
}

#[derive(Debug, Default)]
struct State {
    used: u64,
    peak: u64,
}

/// Presupuesto de memoria compartido por todos los trabajos de un motor.
pub struct MemoryBudget {
    limit: u64,
    state: Mutex<State>,
    reclaimers: Mutex<Vec<Weak<dyn Reclaim>>>,
}

impl std::fmt::Debug for MemoryBudget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoryBudget")
            .field("limit", &self.limit)
            .field("used", &self.used())
            .field("peak", &self.peak())
            .finish()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // El estado son contadores: siguen siendo válidos aunque otro hilo
    // haya hecho panic con el candado tomado.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl MemoryBudget {
    /// Crea un presupuesto de `limit` bytes.
    pub fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            limit,
            state: Mutex::new(State::default()),
            reclaimers: Mutex::new(Vec::new()),
        })
    }

    /// Crea un presupuesto a partir de un [`MemoryLimit`].
    pub fn from_limit(limit: MemoryLimit) -> Result<Arc<Self>> {
        Ok(Self::new(limit.resolve()?))
    }

    /// Límite en bytes.
    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// Bytes reservados ahora.
    pub fn used(&self) -> u64 {
        lock(&self.state).used
    }

    /// Máximo de bytes reservados desde la creación o el último
    /// [`MemoryBudget::reset_peak`].
    pub fn peak(&self) -> u64 {
        lock(&self.state).peak
    }

    /// Reinicia el pico al uso actual.
    pub fn reset_peak(&self) {
        let mut s = lock(&self.state);
        s.peak = s.used;
    }

    /// Registra un liberador de memoria prescindible.
    pub fn register_reclaimer(&self, r: Weak<dyn Reclaim>) {
        let mut v = lock(&self.reclaimers);
        v.retain(|w| w.strong_count() > 0);
        v.push(r);
    }

    fn take(self: &Arc<Self>, bytes: u64) -> Option<Reservation> {
        let mut s = lock(&self.state);
        if s.used.checked_add(bytes)? > self.limit {
            return None;
        }
        s.used += bytes;
        s.peak = s.peak.max(s.used);
        Some(Reservation {
            budget: Arc::clone(self),
            bytes,
        })
    }

    /// Reserva `bytes` si caben, sin pedir memoria a los liberadores.
    /// Para memoria prescindible (cachés).
    pub fn try_reserve_no_reclaim(self: &Arc<Self>, bytes: u64) -> Option<Reservation> {
        self.take(bytes)
    }

    /// Reserva `bytes` si caben; si no, pide a los liberadores que suelten
    /// memoria prescindible y reintenta una vez. No bloquea.
    pub fn try_reserve(self: &Arc<Self>, bytes: u64) -> Option<Reservation> {
        if let Some(r) = self.take(bytes) {
            return Some(r);
        }
        if bytes > self.limit {
            return None;
        }
        let wanted = bytes.saturating_sub(self.limit.saturating_sub(self.used()));
        // Sin candados tomados: los liberadores sueltan reservas.
        let reclaimers: Vec<Arc<dyn Reclaim>> = lock(&self.reclaimers)
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for r in reclaimers {
            r.reclaim(wanted);
        }
        self.take(bytes)
    }

    /// Como [`MemoryBudget::try_reserve`], pero si `bytes` supera el límite
    /// total devuelve un error explicativo (nunca cabrá).
    pub fn check_fits(&self, bytes: u64, what: &str) -> Result<()> {
        if bytes > self.limit {
            return Err(FloRastError::OutOfMemory {
                needed: bytes,
                context: format!(
                    "{what} ({:.1} MiB; el límite de memoria es {:.1} MiB). \
                     Aumente el límite de memoria o reduzca el tamaño de bloque",
                    bytes as f64 / MIB as f64,
                    self.limit as f64 / MIB as f64
                ),
            });
        }
        Ok(())
    }

    fn release(&self, bytes: u64) {
        let mut s = lock(&self.state);
        s.used = s.used.saturating_sub(bytes);
    }
}

/// Bytes reservados en un [`MemoryBudget`]; se devuelven al soltarla.
#[derive(Debug)]
pub struct Reservation {
    budget: Arc<MemoryBudget>,
    bytes: u64,
}

impl Reservation {
    /// Bytes reservados.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Separa `bytes` de esta reserva en una reserva nueva (el total
    /// reservado no cambia). Para entregar parte de la memoria de un bloque a
    /// algo que puede vivir más que él (p. ej. una tesela compartida).
    pub fn split(&mut self, bytes: u64) -> Result<Reservation> {
        if bytes > self.bytes {
            return Err(FloRastError::internal(format!(
                "se quisieron separar {bytes} bytes de una reserva de {}",
                self.bytes
            )));
        }
        self.bytes -= bytes;
        Ok(Reservation {
            budget: Arc::clone(&self.budget),
            bytes,
        })
    }

    /// Suma `other` a esta reserva (deben ser del mismo presupuesto).
    pub fn absorb(&mut self, mut other: Reservation) -> Result<()> {
        if !Arc::ptr_eq(&self.budget, &other.budget) {
            return Err(FloRastError::internal(
                "se quisieron unir reservas de presupuestos distintos",
            ));
        }
        self.bytes += other.bytes;
        other.bytes = 0;
        Ok(())
    }

    /// Reduce la reserva a `bytes` (si ya es menor, no hace nada) y devuelve
    /// la diferencia al presupuesto.
    pub fn shrink_to(&mut self, bytes: u64) {
        if bytes < self.bytes {
            self.budget.release(self.bytes - bytes);
            self.bytes = bytes;
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.budget.release(self.bytes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_release_and_peak() {
        let b = MemoryBudget::new(100);
        let r1 = b.try_reserve(60);
        assert!(r1.is_some());
        assert!(b.try_reserve(50).is_none());
        let mut r2 = b.try_reserve(40);
        assert_eq!(b.used(), 100);
        if let Some(r) = r2.as_mut() {
            r.shrink_to(10);
            let part = r.split(4);
            assert!(part.as_ref().is_ok_and(|p| p.bytes() == 4));
            assert!(r.split(7).is_err());
            assert_eq!(b.used(), 70);
            drop(part);
            assert_eq!(b.used(), 66);
            r.shrink_to(10); // no crece
        }
        assert_eq!(b.used(), 66);
        drop(r1);
        drop(r2);
        assert_eq!(b.used(), 0);
        assert_eq!(b.peak(), 100);
        assert!(b.try_reserve(101).is_none());
        assert!(b.check_fits(101, "x").is_err());
    }

    struct Hoard(Mutex<Vec<Reservation>>);
    impl Reclaim for Hoard {
        fn reclaim(&self, _wanted: u64) {
            lock(&self.0).clear();
        }
    }

    #[test]
    fn reclaim_frees_prescindible_memory() {
        let b = MemoryBudget::new(100);
        let hoard = Arc::new(Hoard(Mutex::new(Vec::new())));
        if let Some(r) = b.try_reserve_no_reclaim(80) {
            lock(&hoard.0).push(r);
        }
        let w: Weak<dyn Reclaim> = Arc::downgrade(&(Arc::clone(&hoard) as Arc<dyn Reclaim>));
        b.register_reclaimer(w);
        assert!(b.try_reserve_no_reclaim(50).is_none());
        let r = b.try_reserve(50);
        assert!(r.is_some());
        assert_eq!(b.used(), 50);
    }

    #[test]
    fn auto_limit_uses_cgroup_and_floor() {
        let m = SystemMemory {
            total: 8 << 30,
            available: 4 << 30,
            cgroup_free: Some(1 << 30),
        };
        assert_eq!(m.auto_limit(), 512 << 20);
        let m = SystemMemory {
            total: 8 << 30,
            available: 10 << 20,
            cgroup_free: None,
        };
        assert_eq!(m.auto_limit(), AUTO_FLOOR);
        assert!(MemoryLimit::Bytes(0).resolve().is_err());
        assert!(MemoryLimit::Auto.resolve().is_ok_and(|v| v >= AUTO_FLOOR));
    }
}
