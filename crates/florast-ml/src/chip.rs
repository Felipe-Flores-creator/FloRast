// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Lectura de un chip dentro del presupuesto de memoria del motor.
//!
//! Antes de leer se reserva todo lo que el chip necesita: la carga de la
//! fuente (teselas comprimidas y su descompresión), el bloque decodificado y
//! la imagen `f32` del chip. Si no cabe, se devuelve
//! [`FloRastError::OutOfMemory`] sin haber leído nada. Mientras el [`Chip`]
//! existe, su imagen queda reservada; al soltarlo se libera.

use florast_core::{
    BlockSource, CancelToken, Element, FloRastError, Reservation, Result, SourceCtx, Window,
    with_block,
};
use ndarray::Array3;

/// Imagen de un chip, en `f32`, con NaN donde no hay dato.
#[derive(Debug)]
pub struct Chip {
    /// Ventana del chip en el ráster.
    pub window: Window,
    /// Imagen `(bandas, filas, columnas)`.
    pub image: Array3<f32>,
    _memory: Reservation,
}

/// Bytes de la imagen `f32` de un chip de `size × size` con `bands` bandas,
/// más su máscara `u8`.
pub fn chip_bytes(bands: usize, size: usize) -> u64 {
    (bands as u64) * (size as u64) * (size as u64) * 4 + (size as u64) * (size as u64)
}

pub(crate) fn reserve(ctx: &SourceCtx<'_>, bytes: u64, what: &str) -> Result<Reservation> {
    ctx.budget.check_fits(bytes, what)?;
    ctx.budget
        .try_reserve(bytes)
        .ok_or_else(|| FloRastError::OutOfMemory {
            needed: bytes,
            context: format!("{what}: no queda memoria libre en el presupuesto del motor"),
        })
}

/// Lee el chip `window` de `src` (todas sus bandas) como `f32`; los píxeles
/// iguales al nodata del ráster quedan NaN.
pub async fn read_chip(
    src: &dyn BlockSource,
    window: Window,
    ctx: &SourceCtx<'_>,
    cancel: &CancelToken,
) -> Result<Chip> {
    read_chip_with(src, window, ctx, cancel, true).await
}

/// Como [`read_chip`], pero con `use_nodata = false` el valor nodata
/// declarado se conserva tal cual (solo los no finitos quedan NaN). Sirve
/// cuando el nodata es también un valor válido: p. ej. fotos RGB de 8 bits
/// con nodata 255, donde 255 es además el blanco.
pub async fn read_chip_with(
    src: &dyn BlockSource,
    window: Window,
    ctx: &SourceCtx<'_>,
    cancel: &CancelToken,
    use_nodata: bool,
) -> Result<Chip> {
    let spec = src.spec();
    if window.col + window.width > spec.width || window.row + window.height > spec.height {
        return Err(FloRastError::InvalidInput(format!(
            "el chip {window:?} sale del ráster ({}×{})",
            spec.width, spec.height
        )));
    }
    cancel.check()?;
    let image_bytes = (spec.bands * window.pixels() * 4) as u64;
    let memory = reserve(ctx, image_bytes, "la imagen del chip")?;
    let plan = src.plan(window, ctx)?;
    let cost = plan.cost();
    let load = reserve(ctx, cost.load, "la lectura del chip")?;
    let decoded = reserve(ctx, cost.decoded, "el bloque decodificado del chip")?;
    let fetched = plan.start(load).await?;
    cancel.check()?;
    let block = fetched.decode(cancel)?;
    let nodata = if use_nodata { spec.nodata } else { None };
    let image = with_block!(&block, a => {
        let mut out = Vec::new();
        out.try_reserve_exact(a.len()).map_err(|_| FloRastError::OutOfMemory {
            needed: image_bytes,
            context: "la imagen del chip: el sistema no pudo reservarla".into(),
        })?;
        out.extend(a.iter().map(|v| {
            let x = v.to_f64();
            if nodata == Some(x) || !x.is_finite() { f32::NAN } else { x as f32 }
        }));
        Array3::from_shape_vec(a.dim(), out)
            .map_err(|e| FloRastError::internal(format!("forma del chip: {e}")))?
    });
    drop(block);
    drop(decoded);
    if image.dim() != (spec.bands, window.height, window.width) {
        return Err(FloRastError::internal(
            "la fuente entregó un bloque de otro tamaño",
        ));
    }
    Ok(Chip {
        window,
        image,
        _memory: memory,
    })
}
