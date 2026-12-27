// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Lector protegido: ninguna petición de bytes puede pasar del final del
//! archivo ni de un tope fijo.
//!
//! Motivo (hallado con la prueba de mutaciones de la Fase 1): con un TIFF
//! corrupto, `async-tiff` puede pedir un rango del tamaño que declare la
//! cabecera (p. ej. 64 GB), y la capa de almacenamiento reserva un buffer de
//! ese tamaño de forma infalible, así que el proceso aborta. Aquí cada rango se
//! recorta al tamaño real del archivo y se rechaza si supera el tope.
//!
//! También agrupa rangos cercanos en una sola petición (coalescencia) con
//! `object_store::coalesce_ranges`, y cuenta peticiones y bytes leídos. La
//! regla de agrupación se replica en [`merge_ranges`] para que el planificador
//! sepa **antes** de leer cuántos bytes ocupará la lectura (prueba
//! `merge_matches_object_store`).
//!
//! Reintentos: `object_store` reintenta los fallos de la petición, pero no los
//! del cuerpo de la respuesta (conexión cortada a mitad, cuerpo truncado).
//! Aquí se reintenta la lectura de un rango con backoff exponencial cuando el
//! error es de transporte HTTP y `object_store` no lo reintentó ya, dentro de
//! `max_retries` y `retry_timeout` (prueba `faults.rs`).

use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_tiff::error::{AsyncTiffError, AsyncTiffResult};
use async_tiff::reader::{AsyncFileReader, ObjectReader};
use bytes::Bytes;

/// Tope por petición individual.
pub const MAX_REQUEST_BYTES: u64 = 256 * 1024 * 1024;

/// Contadores de E/S de una fuente.
#[derive(Debug, Default)]
pub struct IoStats {
    requests: AtomicU64,
    bytes: AtomicU64,
    retries: AtomicU64,
}

impl IoStats {
    /// Lecturas de rango repetidas tras un fallo transitorio.
    pub fn retries(&self) -> u64 {
        self.retries.load(Ordering::Relaxed)
    }
    /// Peticiones de bytes hechas al almacenamiento.
    pub fn requests(&self) -> u64 {
        self.requests.load(Ordering::Relaxed)
    }
    /// Bytes recibidos del almacenamiento.
    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// Rangos ordenados que cubren `ranges`, uniendo los separados por como
/// máximo `gap` bytes. Misma regla que `object_store::util::merge_ranges`.
pub(crate) fn merge_ranges(ranges: &[Range<u64>], gap: u64) -> Vec<Range<u64>> {
    let mut sorted = ranges.to_vec();
    sorted.sort_unstable_by_key(|r| r.start);
    let mut out: Vec<Range<u64>> = Vec::with_capacity(sorted.len());
    for r in sorted {
        match out.last_mut() {
            Some(last) if r.start.checked_sub(last.end).is_none_or(|d| d <= gap) => {
                last.end = last.end.max(r.end);
            }
            _ => out.push(r),
        }
    }
    out
}

/// Política de reintento de lecturas de rango (solo fuentes remotas).
#[derive(Debug, Clone, Copy)]
pub(crate) struct RetryPolicy {
    pub max_retries: usize,
    pub retry_timeout: Duration,
}

impl RetryPolicy {
    pub(crate) const NONE: Self = Self {
        max_retries: 0,
        retry_timeout: Duration::ZERO,
    };
}

/// `true` si el error es un fallo de transporte HTTP del cuerpo de la
/// respuesta, que `object_store` no reintenta. Los fallos de la petición
/// llegan envueltos en su error de reintento (ya reintentados) y no cuentan.
fn is_transient(e: &AsyncTiffError) -> bool {
    match e {
        AsyncTiffError::ObjectStore(object_store::Error::Generic { source, .. }) => {
            source.is::<object_store::client::HttpError>()
        }
        _ => false,
    }
}

/// Envoltorio de [`ObjectReader`] que valida cada rango antes de pedirlo.
#[derive(Debug, Clone)]
pub(crate) struct GuardedReader {
    inner: ObjectReader,
    /// Tamaño del archivo, si el almacén lo informa.
    size: Option<u64>,
    /// Distancia máxima entre rangos para pedirlos juntos.
    gap: u64,
    retry: RetryPolicy,
    stats: Arc<IoStats>,
}

impl GuardedReader {
    pub(crate) fn new(
        inner: ObjectReader,
        size: Option<u64>,
        gap: u64,
        retry: RetryPolicy,
    ) -> Self {
        Self {
            inner,
            size,
            gap,
            retry,
            stats: Arc::new(IoStats::default()),
        }
    }

    pub(crate) fn stats(&self) -> &Arc<IoStats> {
        &self.stats
    }

    /// Rangos que se pedirán realmente para leer `ranges` (recortados y
    /// agrupados). Falla igual que la lectura si algún rango no es válido.
    pub(crate) fn plan(&self, ranges: &[Range<u64>]) -> AsyncTiffResult<Vec<Range<u64>>> {
        let checked = ranges
            .iter()
            .map(|r| self.clamp(r.clone()))
            .collect::<AsyncTiffResult<Vec<_>>>()?;
        let merged = merge_ranges(&checked, self.gap);
        let total: u64 = merged.iter().map(|r| r.end - r.start).sum();
        if total > MAX_REQUEST_BYTES {
            return Err(AsyncTiffError::General(format!(
                "se pidieron {total} bytes en una sola lectura (tope {MAX_REQUEST_BYTES})"
            )));
        }
        for m in &merged {
            if m.end - m.start > MAX_REQUEST_BYTES {
                return Err(AsyncTiffError::General(format!(
                    "una petición agrupada de {} bytes supera el tope {MAX_REQUEST_BYTES}",
                    m.end - m.start
                )));
            }
        }
        Ok(merged)
    }

    async fn fetch_counted(&self, r: Range<u64>) -> AsyncTiffResult<Bytes> {
        let start = Instant::now();
        let mut delay = Duration::from_millis(250);
        let mut attempt = 0;
        loop {
            self.stats.requests.fetch_add(1, Ordering::Relaxed);
            match self.inner.get_bytes(r.clone()).await {
                Ok(b) => {
                    if b.len() as u64 != r.end - r.start {
                        // Un servidor que devuelve menos bytes de los pedidos.
                        return Err(AsyncTiffError::EndOfFile(r.end - r.start, b.len() as u64));
                    }
                    self.stats
                        .bytes
                        .fetch_add(b.len() as u64, Ordering::Relaxed);
                    return Ok(b);
                }
                Err(e)
                    if attempt < self.retry.max_retries
                        && start.elapsed() + delay < self.retry.retry_timeout
                        && is_transient(&e) =>
                {
                    attempt += 1;
                    self.stats.retries.fetch_add(1, Ordering::Relaxed);
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(5));
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn clamp(&self, r: Range<u64>) -> AsyncTiffResult<Range<u64>> {
        if r.end < r.start {
            return Err(AsyncTiffError::General(format!(
                "rango de bytes inválido {r:?}"
            )));
        }
        let r = match self.size {
            Some(size) if r.start >= size && r.end > r.start => {
                return Err(AsyncTiffError::EndOfFile(r.end, size));
            }
            Some(size) => r.start..r.end.min(size),
            None => r,
        };
        if r.end - r.start > MAX_REQUEST_BYTES {
            return Err(AsyncTiffError::General(format!(
                "la cabecera pide leer {} bytes de una vez (tope {MAX_REQUEST_BYTES}): archivo corrupto",
                r.end - r.start
            )));
        }
        Ok(r)
    }
}

#[async_trait::async_trait]
impl AsyncFileReader for GuardedReader {
    async fn get_bytes(&self, range: Range<u64>) -> AsyncTiffResult<Bytes> {
        let r = self.clamp(range)?;
        self.fetch_counted(r).await
    }

    async fn get_byte_ranges(&self, ranges: Vec<Range<u64>>) -> AsyncTiffResult<Vec<Bytes>> {
        // Valida exactamente lo que `plan` validó.
        self.plan(&ranges)?;
        let checked = ranges
            .into_iter()
            .map(|r| self.clamp(r))
            .collect::<AsyncTiffResult<Vec<_>>>()?;
        object_store::coalesce_ranges(&checked, |r| self.fetch_counted(r), self.gap).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_rule() {
        let r = merge_ranges(&[10..20, 0..5, 25..30, 100..110, 21..22], 5);
        assert_eq!(r, vec![0..30, 100..110]);
        assert_eq!(merge_ranges(&[0..10, 5..8], 0), vec![0..10]);
        assert_eq!(merge_ranges(&[0..10, 11..12], 0), vec![0..10, 11..12]);
        assert_eq!(merge_ranges(&[0..10, 10..12], 0), vec![0..12]);
        assert!(merge_ranges(&[], 0).is_empty());
    }

    /// Lo que pide `object_store::coalesce_ranges` coincide con `merge_ranges`.
    #[test]
    fn merge_matches_object_store() {
        let mut seed = 7u64;
        let mut next = |m: u64| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) % m
        };
        for _ in 0..300 {
            let n = 1 + next(12) as usize;
            let ranges: Vec<Range<u64>> = (0..n)
                .map(|_| {
                    let s = next(5000);
                    s..s + 1 + next(400)
                })
                .collect();
            let gap = next(300);
            let fetched = std::sync::Mutex::new(Vec::new());
            let fut = object_store::coalesce_ranges(
                &ranges,
                |r| {
                    fetched
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push(r.clone());
                    let len = (r.end - r.start) as usize;
                    async move { Ok::<_, std::io::Error>(Bytes::from(vec![0u8; len])) }
                },
                gap,
            );
            let out = futures::executor::block_on(fut);
            assert!(out.is_ok());
            let mut got = fetched.into_inner().unwrap_or_else(|e| e.into_inner());
            got.sort_unstable_by_key(|r| r.start);
            assert_eq!(got, merge_ranges(&ranges, gap), "{ranges:?} gap={gap}");
        }
    }
}
