// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Caché de teselas decodificadas con cargas compartidas, cargada al
//! presupuesto de memoria.
//!
//! Evita leer y decodificar varias veces la misma tesela de origen cuando
//! varios bloques de salida la necesitan (grillas no alineadas y, en la
//! Fase 4, bloques vecinos que reproyectan desde las mismas teselas).
//!
//! - Cada entrada es un [`TileFuture`] compartido: el primer bloque que
//!   necesita la tesela crea la carga y la registra; los siguientes, aunque
//!   estén en vuelo al mismo tiempo, esperan **la misma** carga.
//! - Cada tesela lleva su propia [`Reservation`] (separada de la del bloque que
//!   la cargó): la memoria vuelve al presupuesto cuando se suelta la **última**
//!   referencia, no al desalojarla, así que lo reservado nunca es menor que lo
//!   vivo.
//! - El presupuesto puede pedir memoria a la caché ([`Reclaim`]): desaloja las
//!   entradas menos usadas recientemente.
//! - Una carga fallida no se reutiliza: la siguiente consulta la trata como
//!   ausente.

use std::any::Any;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use futures::future::{BoxFuture, FutureExt, Shared};

use crate::error::{FloRastError, Result};
use crate::memory::{MemoryBudget, Reclaim, Reservation};

/// Identificador único de una fuente, para formar claves de caché.
pub fn next_source_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Clave de una tesela: fuente + identificador dentro de la fuente.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TileKey {
    /// Fuente ([`next_source_id`]).
    pub source: u64,
    /// Tesela dentro de la fuente (p. ej. IFD, fila y columna codificadas).
    pub tile: u64,
}

/// Tesela decodificada, con la reserva que cubre su memoria.
pub struct CachedTile {
    value: Box<dyn Any + Send + Sync>,
    _reservation: Reservation,
}

impl CachedTile {
    /// Envuelve un valor y su reserva.
    pub fn new<T: Any + Send + Sync>(value: T, reservation: Reservation) -> Self {
        Self {
            value: Box::new(value),
            _reservation: reservation,
        }
    }

    /// Valor, si es del tipo `T`.
    pub fn get<T: Any>(&self) -> Option<&T> {
        self.value.downcast_ref()
    }
}

/// Resultado compartible de una carga.
pub type TileResult = std::result::Result<Arc<CachedTile>, Arc<FloRastError>>;

/// Carga de una tesela, compartida por todos los que la esperan.
pub type TileFuture = Shared<BoxFuture<'static, TileResult>>;

/// Convierte un futuro de carga en un [`TileFuture`].
pub fn share_tile(f: BoxFuture<'static, Result<Arc<CachedTile>>>) -> TileFuture {
    f.map(|r| r.map_err(Arc::new)).boxed().shared()
}

/// Espera una tesela compartida.
pub async fn await_tile(f: TileFuture) -> Result<Arc<CachedTile>> {
    f.await.map_err(|e| e.duplicate())
}

struct Entry {
    fut: TileFuture,
    bytes: u64,
    tick: u64,
}

#[derive(Default)]
struct State {
    map: HashMap<TileKey, Entry>,
    lru: BTreeMap<u64, TileKey>, // tick → clave
    tick: u64,
    bytes: u64,
    hits: u64,
    misses: u64,
    /// Cargas registradas (cada una es una lectura y decodificación).
    loads: u64,
    /// Teselas distintas cargadas alguna vez (16 B por tesela: unas pocas
    /// MiB aun para una región entera; sirve para medir lecturas repetidas).
    seen: HashSet<TileKey>,
}

impl State {
    fn remove(&mut self, key: &TileKey) -> Option<TileFuture> {
        let e = self.map.remove(key)?;
        self.lru.remove(&e.tick);
        self.bytes -= e.bytes;
        Some(e.fut)
    }

    fn pop_lru(&mut self) -> Option<TileFuture> {
        let (_, key) = self.lru.pop_first()?;
        let e = self.map.remove(&key)?;
        self.bytes -= e.bytes;
        Some(e.fut)
    }
}

/// Estadísticas de la caché.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CacheStats {
    /// Consultas que encontraron la tesela (cargada o en carga).
    pub hits: u64,
    /// Consultas sin acierto (la tesela se carga).
    pub misses: u64,
    /// Bytes retenidos ahora.
    pub bytes: u64,
    /// Entradas retenidas ahora.
    pub entries: usize,
    /// Cargas registradas desde que se creó la caché (lecturas de teselas).
    pub loads: u64,
    /// Teselas distintas entre esas cargas. `loads / distinct` es cuántas
    /// veces, en promedio, se leyó cada tesela.
    pub distinct: u64,
}

/// Caché LRU de teselas con tope de bytes.
pub struct TileCache {
    max_bytes: u64,
    state: Mutex<State>,
}

impl std::fmt::Debug for TileCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TileCache")
            .field("max_bytes", &self.max_bytes)
            .field("stats", &self.stats())
            .finish()
    }
}

impl TileCache {
    /// Crea una caché de como máximo `max_bytes` y la registra como
    /// liberadora en `budget`.
    pub fn new(budget: &MemoryBudget, max_bytes: u64) -> Arc<Self> {
        let cache = Arc::new(Self {
            max_bytes,
            state: Mutex::new(State::default()),
        });
        let as_reclaim: Arc<dyn Reclaim> = Arc::clone(&cache) as Arc<dyn Reclaim>;
        budget.register_reclaimer(Arc::downgrade(&as_reclaim));
        cache
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Busca una tesela (cargada o en carga) y la marca como usada.
    pub fn get(&self, key: TileKey) -> Option<TileFuture> {
        let mut s = self.lock();
        let failed = s
            .map
            .get(&key)
            .is_some_and(|e| matches!(e.fut.peek(), Some(Err(_))));
        if failed {
            let old = s.remove(&key);
            s.misses += 1;
            drop(s);
            drop(old);
            return None;
        }
        s.tick += 1;
        let tick = s.tick;
        let found = s.map.get_mut(&key).map(|e| {
            let old = e.tick;
            e.tick = tick;
            (e.fut.clone(), old)
        });
        match found {
            Some((fut, old)) => {
                s.lru.remove(&old);
                s.lru.insert(tick, key);
                s.hits += 1;
                Some(fut)
            }
            None => {
                s.misses += 1;
                None
            }
        }
    }

    /// Registra la carga de una tesela de `bytes` bytes (decodificada),
    /// desalojando las menos usadas hasta respetar el tope. Una tesela mayor
    /// que el tope queda sola en la caché (así los bloques en vuelo que la
    /// necesitan comparten la carga); su memoria la cubre su propia reserva.
    /// Con tope 0 no se guarda nada.
    pub fn insert(&self, key: TileKey, fut: TileFuture, bytes: u64) {
        let mut dropped = Vec::new();
        let mut s = self.lock();
        s.loads += 1;
        s.seen.insert(key);
        if self.max_bytes == 0 {
            drop(s);
            return;
        }
        if let Some(old) = s.remove(&key) {
            dropped.push(old);
        }
        while s.bytes + bytes > self.max_bytes {
            match s.pop_lru() {
                Some(e) => dropped.push(e),
                None => break,
            }
        }
        s.tick += 1;
        let tick = s.tick;
        s.map.insert(key, Entry { fut, bytes, tick });
        s.lru.insert(tick, key);
        s.bytes += bytes;
        drop(s);
        drop(dropped); // fuera del candado: soltar reservas no debe esperar a la caché
    }

    /// Vacía la caché.
    pub fn clear(&self) {
        let drained: Vec<TileFuture> = {
            let mut s = self.lock();
            s.lru.clear();
            s.bytes = 0;
            s.map.drain().map(|(_, e)| e.fut).collect()
        };
        drop(drained);
    }

    /// Quita las cargas que no terminaron con éxito (en curso o fallidas).
    ///
    /// El motor la llama cuando un trabajo termina con error o cancelación:
    /// una carga abandonada nadie la vuelve a sondear, y retendría su reserva
    /// de carga (comprimido + descomprimido) en la caché hasta ser desalojada.
    /// Un trabajo que todavía espera una de esas cargas conserva su propia
    /// copia del futuro y no se ve afectado.
    pub fn drop_unfinished(&self) {
        let drained: Vec<TileFuture> = {
            let mut s = self.lock();
            let keys: Vec<TileKey> = s
                .map
                .iter()
                .filter(|(_, e)| !matches!(e.fut.peek(), Some(Ok(_))))
                .map(|(k, _)| *k)
                .collect();
            keys.iter().filter_map(|k| s.remove(k)).collect()
        };
        drop(drained);
    }

    /// Estadísticas actuales.
    pub fn stats(&self) -> CacheStats {
        let s = self.lock();
        CacheStats {
            hits: s.hits,
            misses: s.misses,
            bytes: s.bytes,
            entries: s.map.len(),
            loads: s.loads,
            distinct: s.seen.len() as u64,
        }
    }
}

impl Reclaim for TileCache {
    fn reclaim(&self, wanted: u64) {
        let evicted = {
            let mut s = self.lock();
            let target = s.bytes.saturating_sub(wanted);
            let mut out = Vec::new();
            while s.bytes > target {
                match s.pop_lru() {
                    Some(e) => out.push(e),
                    None => break,
                }
            }
            out
        };
        drop(evicted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::block_on;

    fn key(t: u64) -> TileKey {
        TileKey { source: 1, tile: t }
    }

    fn ready(budget: &Arc<MemoryBudget>, bytes: u64) -> TileFuture {
        let r = budget.try_reserve(bytes);
        share_tile(
            async move {
                let r = r.ok_or_else(|| FloRastError::internal("sin memoria"))?;
                Ok(Arc::new(CachedTile::new(vec![0u8; bytes as usize], r)))
            }
            .boxed(),
        )
    }

    #[test]
    fn lru_eviction_and_budget_accounting() {
        let budget = MemoryBudget::new(1000);
        let cache = TileCache::new(&budget, 300);
        for t in 0..3 {
            let f = ready(&budget, 100);
            assert!(block_on(await_tile(f.clone())).is_ok());
            cache.insert(key(t), f, 100);
        }
        assert_eq!(budget.used(), 300);
        assert!(cache.get(key(0)).is_some()); // 0 pasa a ser el más reciente
        let f = ready(&budget, 100);
        assert!(block_on(await_tile(f.clone())).is_ok());
        cache.insert(key(3), f, 100); // desaloja 1
        assert!(cache.get(key(1)).is_none());
        assert!(cache.get(key(0)).is_some());
        assert_eq!(budget.used(), 300);

        // Una referencia viva mantiene su reserva aunque se desaloje.
        let held = cache.get(key(2));
        cache.clear();
        assert_eq!(budget.used(), 100);
        drop(held);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn budget_reclaims_from_cache() {
        let budget = MemoryBudget::new(400);
        let cache = TileCache::new(&budget, 400);
        for t in 0..4 {
            let f = ready(&budget, 100);
            assert!(block_on(await_tile(f.clone())).is_ok());
            cache.insert(key(t), f, 100);
        }
        assert_eq!(budget.used(), 400);
        let r = budget.try_reserve(250);
        assert!(r.is_some());
        assert_eq!(cache.stats().entries, 1);
        assert_eq!(budget.used(), 350);
    }

    #[test]
    fn shared_load_runs_once_and_failures_are_not_reused() {
        let budget = MemoryBudget::new(1000);
        let cache = TileCache::new(&budget, 1000);
        let runs = Arc::new(AtomicU64::new(0));
        let r2 = Arc::clone(&runs);
        let b2 = Arc::clone(&budget);
        let f = share_tile(
            async move {
                r2.fetch_add(1, Ordering::Relaxed);
                let r = b2
                    .try_reserve(10)
                    .ok_or_else(|| FloRastError::internal("sin memoria"))?;
                Ok(Arc::new(CachedTile::new(7u32, r)))
            }
            .boxed(),
        );
        cache.insert(key(1), f.clone(), 10);
        let waiters: Vec<_> = (0..5).filter_map(|_| cache.get(key(1))).collect();
        assert_eq!(waiters.len(), 5);
        for w in waiters {
            let t = block_on(await_tile(w));
            assert_eq!(t.ok().and_then(|t| t.get::<u32>().copied()), Some(7));
        }
        assert_eq!(runs.load(Ordering::Relaxed), 1);

        let bad = share_tile(
            async { Err::<Arc<CachedTile>, _>(FloRastError::internal("lectura fallida")) }.boxed(),
        );
        assert!(block_on(await_tile(bad.clone())).is_err());
        cache.insert(key(2), bad, 10);
        assert!(
            cache.get(key(2)).is_none(),
            "una carga fallida no se reutiliza"
        );
    }
}
