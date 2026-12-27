// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Índice temporal en disco: puntos agrupados por bloque de salida.
//!
//! Los puntos se juntan en un buffer de tamaño fijo. Cuando se llena, se
//! ordena por bloque y se escribe de corrido; en memoria queda solo una lista
//! de tramos (bloque, posición, cantidad). Leer un bloque es recorrer sus
//! tramos. Así hay una única escritura secuencial y un único archivo, sin
//! importar cuántos bloques tenga la salida.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use florast_core::{ChunkGrid, FloRastError, MemoryBudget, Reservation, Result};

/// Bytes por punto en disco: columna y fila dentro del bloque (u16) y valor
/// (f32).
pub const RECORD: usize = 8;
/// Buffer de escritura.
const WRITE_BUFFER: usize = 256 * 1024;
/// Buffer de lectura de cada bloque.
pub const READ_BUFFER: usize = 64 * 1024;

#[derive(Debug, Clone, Copy)]
struct Rec {
    block: u32,
    col: u16,
    row: u16,
    value: f32,
}

#[derive(Debug, Clone, Copy)]
struct Extent {
    block: u32,
    count: u32,
    offset: u64,
}

const EXTENT: u64 = size_of::<Extent>() as u64;

/// Archivo temporal que se borra al soltarlo.
#[derive(Debug)]
struct TempFile(PathBuf);

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn no_memory(needed: u64, what: &str, budget: &MemoryBudget) -> FloRastError {
    FloRastError::OutOfMemory {
        needed,
        context: format!(
            "{what} (límite {:.0} MiB, en uso {:.0} MiB). Aumente el límite de memoria",
            budget.limit() as f64 / 1048576.0,
            budget.used() as f64 / 1048576.0
        ),
    }
}

/// Constructor del índice.
pub struct SpillWriter {
    // Orden de los campos: el archivo se cierra antes de borrarlo.
    out: BufWriter<File>,
    tmp: TempFile,
    grid: ChunkGrid,
    buf: Vec<Rec>,
    extents: Vec<Extent>,
    extents_memory: Reservation,
    _buffer_memory: Reservation,
    budget: Arc<MemoryBudget>,
    written: u64,
}

impl SpillWriter {
    /// Crea el índice en `path` para una salida con los bloques de `grid`.
    /// `buffer_bytes` es la memoria del buffer de puntos.
    pub fn create(
        path: PathBuf,
        grid: ChunkGrid,
        buffer_bytes: u64,
        budget: &Arc<MemoryBudget>,
    ) -> Result<Self> {
        let (bw, bh) = grid.block_size();
        if bw > 1 << 16 || bh > 1 << 16 || u32::try_from(grid.len()).is_err() {
            return Err(FloRastError::InvalidInput(format!(
                "la salida tiene {} bloques de {bw}×{bh}: use una resolución menos fina",
                grid.len()
            )));
        }
        let points = (buffer_bytes as usize / size_of::<Rec>()).max(1024);
        let bytes = (points * size_of::<Rec>() + WRITE_BUFFER) as u64;
        let reserve = |b: u64| {
            budget
                .try_reserve(b)
                .ok_or_else(|| no_memory(b, "el buffer de puntos", budget))
        };
        let memory = reserve(bytes)?;
        let extents_memory = reserve(0)?;
        let mut buf = Vec::new();
        buf.try_reserve_exact(points)
            .map_err(|_| no_memory(bytes, "el buffer de puntos", budget))?;
        let file = File::create(&path).map_err(|e| FloRastError::io(&path, e))?;
        Ok(Self {
            out: BufWriter::with_capacity(WRITE_BUFFER, file),
            tmp: TempFile(path),
            grid,
            buf,
            extents: Vec::new(),
            extents_memory,
            _buffer_memory: memory,
            budget: Arc::clone(budget),
            written: 0,
        })
    }

    /// Agrega un punto en la celda (`col`, `row`) de la salida, que debe
    /// estar dentro del ráster.
    pub fn push(&mut self, col: usize, row: usize, value: f32) -> Result<()> {
        if self.buf.len() == self.buf.capacity() {
            self.flush_run()?;
        }
        let (bw, bh) = self.grid.block_size();
        self.buf.push(Rec {
            block: (row / bh * self.grid.blocks_x() + col / bw) as u32,
            col: (col % bw) as u16,
            row: (row % bh) as u16,
            value,
        });
        Ok(())
    }

    fn add_extent(&mut self, e: Extent) -> Result<()> {
        if self.extents.len() == self.extents.capacity() {
            let cap = (self.extents.capacity() * 2).max(1024);
            // Durante la ampliación conviven la lista vieja y la nueva.
            let bytes = cap as u64 * EXTENT;
            let mut more = self
                .budget
                .try_reserve(bytes)
                .ok_or_else(|| no_memory(bytes, "el índice de puntos", &self.budget))?;
            self.extents
                .try_reserve_exact(cap - self.extents.len())
                .map_err(|_| no_memory(bytes, "el índice de puntos", &self.budget))?;
            std::mem::swap(&mut self.extents_memory, &mut more);
        }
        self.extents.push(e);
        Ok(())
    }

    fn flush_run(&mut self) -> Result<()> {
        let mut buf = std::mem::take(&mut self.buf);
        buf.sort_unstable_by_key(|r| r.block);
        for run in buf.chunk_by(|a, b| a.block == b.block) {
            let Some(first) = run.first() else { continue };
            self.add_extent(Extent {
                block: first.block,
                count: run.len() as u32,
                offset: self.written,
            })?;
            for r in run {
                let mut b = [0u8; RECORD];
                b[0..2].copy_from_slice(&r.col.to_le_bytes());
                b[2..4].copy_from_slice(&r.row.to_le_bytes());
                b[4..8].copy_from_slice(&r.value.to_le_bytes());
                self.out
                    .write_all(&b)
                    .map_err(|e| FloRastError::io(&self.tmp.0, e))?;
            }
            self.written += (run.len() * RECORD) as u64;
        }
        buf.clear();
        self.buf = buf;
        Ok(())
    }

    /// Termina el índice y suelta los buffers de escritura.
    pub fn finish(mut self) -> Result<PointIndex> {
        self.flush_run()?;
        self.out
            .flush()
            .map_err(|e| FloRastError::io(&self.tmp.0, e))?;
        let Self {
            out,
            tmp,
            grid,
            mut extents,
            extents_memory,
            written,
            ..
        } = self;
        drop(out);
        extents.sort_unstable_by_key(|e| (e.block, e.offset));
        Ok(PointIndex {
            tmp,
            grid,
            extents,
            _memory: extents_memory,
            bytes: written,
        })
    }
}

/// Índice terminado. Al soltarlo se borra su archivo.
#[derive(Debug)]
pub struct PointIndex {
    tmp: TempFile,
    grid: ChunkGrid,
    extents: Vec<Extent>,
    _memory: Reservation,
    bytes: u64,
}

impl PointIndex {
    /// Grilla de bloques.
    pub fn grid(&self) -> &ChunkGrid {
        &self.grid
    }

    /// Tamaño del archivo temporal.
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Ruta del archivo temporal.
    pub fn path(&self) -> &Path {
        &self.tmp.0
    }

    /// Recorre los puntos del bloque `block`, en el orden en que se leyeron
    /// los lotes, como (columna, fila, valor) dentro del bloque. `check` se
    /// llama con cada buffer leído.
    pub fn for_each(
        &self,
        block: usize,
        mut check: impl FnMut() -> Result<()>,
        mut f: impl FnMut(usize, usize, f32),
    ) -> Result<()> {
        let from = self.extents.partition_point(|e| (e.block as usize) < block);
        let mine = self
            .extents
            .iter()
            .skip(from)
            .take_while(|e| e.block as usize == block);
        let io = |e| FloRastError::io(&self.tmp.0, e);
        let mut file: Option<BufReader<File>> = None;
        let mut buf = vec![0u8; READ_BUFFER];
        for e in mine {
            let r = match &mut file {
                Some(r) => r,
                // Sin buffer propio: `buf` ya agrupa las lecturas.
                None => file.insert(BufReader::with_capacity(
                    0,
                    File::open(&self.tmp.0).map_err(io)?,
                )),
            };
            r.seek(SeekFrom::Start(e.offset)).map_err(io)?;
            let mut left = e.count as usize * RECORD;
            while left > 0 {
                check()?;
                let n = left.min(READ_BUFFER);
                let part = &mut buf[..n];
                r.read_exact(part).map_err(io)?;
                for b in part.as_chunks::<RECORD>().0 {
                    f(
                        usize::from(u16::from_le_bytes([b[0], b[1]])),
                        usize::from(u16::from_le_bytes([b[2], b[3]])),
                        f32::from_le_bytes([b[4], b[5], b[6], b[7]]),
                    );
                }
                left -= n;
            }
        }
        Ok(())
    }
}
