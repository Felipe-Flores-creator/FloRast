// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Asignador global instrumentado: bytes vivos y pico.
//!
//! Uso en un binario o prueba:
//! `#[global_allocator] static A: CountingAlloc = CountingAlloc::new();`

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};

/// Asignador que delega en [`System`] y cuenta bytes.
#[derive(Debug)]
pub struct CountingAlloc {
    live: AtomicU64,
    peak: AtomicU64,
}

impl CountingAlloc {
    /// Crea el asignador.
    pub const fn new() -> Self {
        Self {
            live: AtomicU64::new(0),
            peak: AtomicU64::new(0),
        }
    }

    /// Bytes vivos.
    pub fn live(&self) -> u64 {
        self.live.load(Ordering::Relaxed)
    }

    /// Pico de bytes vivos desde el último `reset_peak`.
    pub fn peak(&self) -> u64 {
        self.peak.load(Ordering::Relaxed)
    }

    /// Reinicia el pico a los bytes vivos actuales.
    pub fn reset_peak(&self) {
        self.peak.store(self.live(), Ordering::Relaxed);
    }

    /// `(vivos, pico)`; si `reset`, reinicia el pico antes de leer.
    pub fn sample(&self, reset: bool) -> (u64, u64) {
        if reset {
            self.reset_peak();
        }
        (self.live(), self.peak())
    }

    fn add(&self, n: usize) {
        let now = self.live.fetch_add(n as u64, Ordering::Relaxed) + n as u64;
        self.peak.fetch_max(now, Ordering::Relaxed);
    }

    fn sub(&self, n: usize) {
        self.live.fetch_sub(n as u64, Ordering::Relaxed);
    }
}

impl Default for CountingAlloc {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: delega cada operación en `System` con los mismos argumentos; solo
// añade contadores atómicos, que no asignan memoria.
unsafe impl GlobalAlloc for CountingAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: mismo contrato que `GlobalAlloc::alloc`.
        let p = unsafe { System.alloc(layout) };
        if !p.is_null() {
            self.add(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: mismo contrato que `GlobalAlloc::alloc_zeroed`.
        let p = unsafe { System.alloc_zeroed(layout) };
        if !p.is_null() {
            self.add(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: `ptr` y `layout` vienen de una asignación de este asignador.
        unsafe { System.dealloc(ptr, layout) };
        self.sub(layout.size());
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: mismo contrato que `GlobalAlloc::realloc`.
        let p = unsafe { System.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            // Durante una realocación que mueve el bloque, ambos existen a la
            // vez: se cuenta el nuevo antes de descontar el viejo.
            self.add(new_size);
            self.sub(layout.size());
        }
        p
    }
}
