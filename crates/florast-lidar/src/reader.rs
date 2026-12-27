// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Lectura de LAS/LAZ por lotes acotados.

use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};

use florast_core::panic::panic_message;
use florast_core::{FloRastError, Result};
use las::{PointData, PointDataBuilder, Reader};

/// Puntos por trozo LAZ que se suponen cuando el archivo usa trozos de
/// tamaño variable (COPC).
const VARIABLE_CHUNK: u64 = 200_000;

/// Atributos de un punto que usa FloRast.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointView {
    /// Coordenadas en el CRS del archivo.
    pub x: f64,
    /// Coordenadas en el CRS del archivo.
    pub y: f64,
    /// Altura.
    pub z: f64,
    /// Intensidad.
    pub intensity: u16,
    /// Clase ASPRS (2 = suelo).
    pub class: u8,
    /// Número de retorno (desde 1).
    pub return_number: u8,
    /// Retornos del pulso.
    pub returns: u8,
    /// Marcado como descartado por quien hizo el archivo.
    pub withheld: bool,
}

/// Un archivo LAS/LAZ abierto.
pub struct PointFile {
    path: PathBuf,
    reader: Reader,
    batch: PointData,
    batch_points: u64,
}

fn corrupt(path: &Path, detail: String) -> FloRastError {
    FloRastError::CorruptFile {
        url: path.display().to_string(),
        detail,
    }
}

fn las_error(path: &Path, e: las::Error) -> FloRastError {
    match e {
        las::Error::Io(e) if e.kind() != std::io::ErrorKind::UnexpectedEof => {
            FloRastError::io(path, e)
        }
        e => corrupt(path, format!("LAS/LAZ no válido: {e}")),
    }
}

/// Un archivo dañado puede provocar un panic en el decodificador: se
/// convierte en un error de archivo.
fn guarded<T>(path: &Path, f: impl FnOnce() -> las::Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f))
        .map_err(|p| corrupt(path, format!("LAS/LAZ no válido ({})", panic_message(&*p))))?
        .map_err(|e| las_error(path, e))
}

/// Bytes que las cabeceras del archivo (VLR y EVLR) ocuparán en memoria al
/// abrirlo. Se averigua sin leerlas, para poder rechazar un archivo cuyas
/// cabeceras no caben en el presupuesto.
pub fn metadata_bytes(path: &Path) -> Result<u64> {
    let io = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => FloRastError::NotFound {
            url: path.display().to_string(),
        },
        _ => FloRastError::io(path, e),
    };
    let mut f = File::open(path).map_err(io)?;
    let size = f.metadata().map_err(io)?.len();
    let mut h = Vec::new();
    Read::by_ref(&mut f)
        .take(375)
        .read_to_end(&mut h)
        .map_err(io)?;
    if h.get(..4) != Some(b"LASF") || h.len() < 227 {
        return Err(corrupt(path, "no es un archivo LAS/LAZ".into()));
    }
    let u32_at = |i: usize| -> Option<u64> {
        let b: [u8; 4] = h.get(i..i + 4)?.try_into().ok()?;
        Some(u64::from(u32::from_le_bytes(b)))
    };
    let u64_at = |i: usize| -> Option<u64> {
        let b: [u8; 8] = h.get(i..i + 8)?.try_into().ok()?;
        Some(u64::from_le_bytes(b))
    };
    let points_at = u32_at(96).unwrap_or(0);
    if points_at > size {
        return Err(corrupt(path, "archivo truncado".into()));
    }
    let mut total = points_at;
    // EVLR (LAS 1.4): se recorren sus cabeceras de 60 bytes.
    if h.get(25) >= Some(&4)
        && let (Some(mut at), Some(n)) = (u64_at(235), u32_at(243))
    {
        for _ in 0..n {
            let mut e = [0u8; 60];
            if at >= size || f.seek(SeekFrom::Start(at)).is_err() || f.read_exact(&mut e).is_err() {
                break;
            }
            let mut len = [0u8; 8];
            len.copy_from_slice(&e[20..28]);
            let len = u64::from_le_bytes(len);
            total = total.saturating_add(len.saturating_add(60));
            at = at.saturating_add(len).saturating_add(60);
        }
    }
    Ok(total)
}

impl PointFile {
    /// Abre el archivo (lee solo las cabeceras). `batch_bytes` acota el lote
    /// de puntos sin comprimir que se mantiene en memoria.
    pub fn open(path: &Path, batch_bytes: u64) -> Result<Self> {
        let f = File::open(path).map_err(|e| FloRastError::io(path, e))?;
        let reader = guarded(path, || Reader::new(BufReader::new(f)))?;
        let batch = PointDataBuilder::new().for_header(reader.header()).build();
        let batch_points = (batch_bytes / batch.record_len().max(1) as u64).max(1);
        Ok(Self {
            path: path.to_owned(),
            reader,
            batch,
            batch_points,
        })
    }

    /// Cabecera.
    pub fn header(&self) -> &las::Header {
        self.reader.header()
    }

    /// Cota de la memoria del descompresor LAZ: guarda un trozo comprimido
    /// (por capas, en los formatos de punto 6 o más). 0 en LAS.
    pub fn decoder_bytes(&self) -> u64 {
        let h = self.header();
        if !h.point_format().is_compressed {
            return 0;
        }
        let chunk = h
            .laz_vlr()
            .ok()
            .filter(|v| !v.uses_variable_size_chunks())
            .map_or(VARIABLE_CHUNK, |v| u64::from(v.chunk_size()))
            .min(h.number_of_points());
        // Como mucho lo que ocupa sin comprimir, más las tablas de los modelos.
        chunk * self.batch.record_len() as u64 + (2 << 20)
    }

    /// Lee el lote siguiente y llama a `f` por cada punto. Devuelve cuántos
    /// leyó (0 al final).
    pub fn next_batch(&mut self, mut f: impl FnMut(PointView) -> Result<()>) -> Result<u64> {
        let Self {
            path,
            reader,
            batch,
            batch_points,
        } = self;
        let n = guarded(path, || reader.fill_points(*batch_points, batch))?;
        let extended = batch.format().is_extended;
        let t = *batch.transforms();
        for r in batch.raw_bytes().chunks_exact(batch.record_len().max(20)) {
            let i = |k: usize| i32::from_le_bytes([r[k], r[k + 1], r[k + 2], r[k + 3]]);
            // Formatos 6–10: retornos de 4 bits, banderas en el byte 15 y
            // clase en el 16. Formatos 0–5: todo en los bytes 14 y 15.
            let (return_number, returns, withheld, class) = if extended {
                (r[14] & 15, r[14] >> 4, r[15] & 0b100 != 0, r[16])
            } else {
                (r[14] & 7, (r[14] >> 3) & 7, r[15] & 0x80 != 0, r[15] & 31)
            };
            f(PointView {
                x: t.x.direct(i(0)),
                y: t.y.direct(i(4)),
                z: t.z.direct(i(8)),
                intensity: u16::from_le_bytes([r[12], r[13]]),
                class,
                return_number,
                returns,
                withheld,
            })?;
        }
        Ok(n)
    }
}
