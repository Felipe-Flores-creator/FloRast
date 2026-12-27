// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Decodificadores de teselas TIFF con tope de salida y asignación falible.
//!
//! Sustituyen a los decodificadores por defecto de `async-tiff`, que crecen sin
//! límite (riesgo de bomba de descompresión) y, en el caso de LZW, hacen
//! `expect` ante datos corruptos (un archivo malformado provocaría un panic).
//!
//! El tamaño máximo de salida se deriva de la cabecera: píxeles de la tesela ×
//! muestras × bytes por muestra. Cualquier salida mayor es un error.

use std::io::{Cursor, Read};

use async_tiff::decoder::{Decoder, DecoderRegistry};
use async_tiff::error::{AsyncTiffError, AsyncTiffResult};
use async_tiff::tags::{Compression, PhotometricInterpretation};
use bytes::Bytes;

/// Algoritmos soportados.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    None,
    Deflate,
    Lzw,
    Zstd,
    /// JPEG de 8 bits (ortomosaicos de dron y fotos aéreas). Los colores
    /// YCbCr se entregan convertidos a RGB, como hace GDAL por defecto.
    Jpeg,
}

/// Compresiones que FloRast sabe leer (para avisar al abrir el archivo).
pub fn is_supported(c: Compression) -> bool {
    matches!(
        c,
        Compression::None
            | Compression::Deflate
            | Compression::OldDeflate
            | Compression::LZW
            | Compression::ZSTD
            | Compression::ModernJPEG
    )
}

/// Decodificador acotado para una IFD concreta.
#[derive(Debug, Clone)]
struct BoundedDecoder {
    codec: Codec,
    /// Píxeles de una tesela completa (`tile_width × tile_height`).
    tile_pixels: usize,
}

/// Construye un registro de decodificadores acotados para teselas de
/// `tile_width × tile_height` píxeles.
pub fn bounded_registry(tile_width: u32, tile_height: u32) -> DecoderRegistry {
    let tile_pixels = (tile_width as usize).saturating_mul(tile_height as usize);
    let mut registry = DecoderRegistry::empty();
    let map = registry.as_mut();
    for (compression, codec) in [
        (Compression::None, Codec::None),
        (Compression::Deflate, Codec::Deflate),
        (Compression::OldDeflate, Codec::Deflate),
        (Compression::LZW, Codec::Lzw),
        (Compression::ZSTD, Codec::Zstd),
        (Compression::ModernJPEG, Codec::Jpeg),
    ] {
        map.insert(compression, Box::new(BoundedDecoder { codec, tile_pixels }));
    }
    registry
}

fn general(msg: String) -> AsyncTiffError {
    AsyncTiffError::General(msg)
}

/// Tamaño máximo legítimo de una tesela descomprimida.
fn max_output(tile_pixels: usize, samples: u16, bits: u16) -> AsyncTiffResult<usize> {
    let bytes_per_sample = usize::from(bits).div_ceil(8);
    tile_pixels
        .checked_mul(usize::from(samples))
        .and_then(|v| v.checked_mul(bytes_per_sample))
        .filter(|&v| v > 0)
        .ok_or_else(|| {
            general(format!(
                "dimensiones de tesela inválidas: {tile_pixels} píxeles × {samples} muestras × {bits} bits"
            ))
        })
}

/// Reserva exactamente `max` bytes de forma falible (nunca aborta por memoria).
fn alloc_exact(max: usize) -> AsyncTiffResult<Vec<u8>> {
    let mut out = Vec::new();
    out.try_reserve_exact(max).map_err(|e| {
        general(format!(
            "sin memoria para descomprimir una tesela de {max} bytes: {e}"
        ))
    })?;
    out.resize(max, 0);
    Ok(out)
}

fn exceeded(max: usize) -> AsyncTiffError {
    general(format!(
        "la tesela descomprimida supera el tamaño esperado ({max} bytes): archivo corrupto o malicioso"
    ))
}

/// Lee de `reader` como máximo `max` bytes en un buffer de tamaño fijo, sin
/// realocaciones. Falla si el flujo contiene más datos.
fn read_bounded<R: Read>(mut reader: R, max: usize) -> AsyncTiffResult<Vec<u8>> {
    let mut out = alloc_exact(max)?;
    let mut filled = 0;
    while filled < max {
        let n = reader.read(&mut out[filled..])?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    if filled == max {
        let mut probe = [0u8; 1];
        if reader.read(&mut probe)? > 0 {
            return Err(exceeded(max));
        }
    }
    out.truncate(filled);
    Ok(out)
}

fn decode_lzw(input: &[u8], max: usize) -> AsyncTiffResult<Vec<u8>> {
    use weezl::{BitOrder, LzwStatus, decode::Decoder as LzwDecoder};
    let mut decoder = LzwDecoder::with_tiff_size_switch(BitOrder::Msb, 8);
    let mut out = alloc_exact(max)?;
    let mut inp = input;
    let mut filled = 0;
    loop {
        let r = decoder.decode_bytes(inp, &mut out[filled..]);
        inp = &inp[r.consumed_in..];
        filled += r.consumed_out;
        match r.status {
            Ok(LzwStatus::Done) => break,
            Ok(LzwStatus::NoProgress) => {
                if filled == max && !inp.is_empty() {
                    return Err(exceeded(max));
                }
                break;
            }
            Ok(LzwStatus::Ok) => {
                if filled == max {
                    let mut probe = [0u8; 1];
                    if decoder.decode_bytes(inp, &mut probe).consumed_out > 0 {
                        return Err(exceeded(max));
                    }
                    break;
                }
                if r.consumed_in == 0 && r.consumed_out == 0 {
                    break;
                }
            }
            Err(e) => return Err(general(format!("datos LZW corruptos: {e}"))),
        }
    }
    out.truncate(filled);
    Ok(out)
}

impl Decoder for BoundedDecoder {
    fn decode_tile(
        &self,
        buffer: Bytes,
        photometric_interpretation: PhotometricInterpretation,
        jpeg_tables: Option<&[u8]>,
        samples_per_pixel: u16,
        bits_per_sample: u16,
        _lerc_parameters: Option<&[u32]>,
    ) -> AsyncTiffResult<Vec<u8>> {
        let max = max_output(self.tile_pixels, samples_per_pixel, bits_per_sample)?;
        match self.codec {
            Codec::None => {
                if buffer.len() > max {
                    return Err(exceeded(max));
                }
                let mut out = Vec::new();
                out.try_reserve_exact(buffer.len()).map_err(|e| {
                    general(format!(
                        "sin memoria para una tesela de {} bytes: {e}",
                        buffer.len()
                    ))
                })?;
                out.extend_from_slice(&buffer);
                Ok(out)
            }
            Codec::Deflate => {
                read_bounded(flate2::read::ZlibDecoder::new(Cursor::new(buffer)), max)
            }
            Codec::Lzw => decode_lzw(&buffer, max),
            Codec::Zstd => {
                let stream = ruzstd::decoding::StreamingDecoder::new(Cursor::new(buffer))
                    .map_err(|e| general(format!("datos ZSTD corruptos: {e}")))?;
                read_bounded(stream, max)
            }
            Codec::Jpeg => decode_jpeg(
                &buffer,
                photometric_interpretation,
                samples_per_pixel,
                jpeg_tables,
                max,
            ),
        }
    }
}

/// JPEG dentro de TIFF: las tablas comunes (`JPEGTables`) van delante de los
/// datos de cada tesela, sin el fin de imagen de las tablas ni el inicio de
/// imagen de la tesela. El decodificador no puede reservar más de `max`.
fn decode_jpeg(
    buffer: &[u8],
    photometric: PhotometricInterpretation,
    samples: u16,
    tables: Option<&[u8]>,
    max: usize,
) -> AsyncTiffResult<Vec<u8>> {
    use jpeg_decoder::{ColorTransform, Decoder as Jpeg};
    let stream: Box<dyn Read + '_> = match tables {
        Some(t) if t.len() >= 4 && buffer.len() >= 2 => {
            Box::new(Cursor::new(&t[..t.len() - 2]).chain(Cursor::new(&buffer[2..])))
        }
        _ => Box::new(Cursor::new(buffer)),
    };
    let mut d = Jpeg::new(stream);
    d.set_max_decoding_buffer_size(max);
    d.set_color_transform(match photometric {
        PhotometricInterpretation::YCbCr => ColorTransform::YCbCr,
        // Bandas independientes. `ColorTransform::None` no sirve con varias:
        // entrega cada línea separada por bandas. `RGB` las intercala sin
        // cambiarlas y `CMYK` las intercala invertidas (se deshace abajo).
        PhotometricInterpretation::RGB
        | PhotometricInterpretation::BlackIsZero
        | PhotometricInterpretation::WhiteIsZero => match samples {
            3 => ColorTransform::RGB,
            4 => ColorTransform::CMYK,
            _ => ColorTransform::None,
        },
        other => {
            return Err(general(format!(
                "JPEG con interpretación de color {other:?} no soportada"
            )));
        }
    });
    let mut out = d
        .decode()
        .map_err(|e| general(format!("datos JPEG corruptos: {e}")))?;
    if out.len() > max {
        return Err(exceeded(max));
    }
    if samples == 4 && photometric != PhotometricInterpretation::YCbCr {
        out.iter_mut().for_each(|v| *v = 255 - *v);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn deflate(data: &[u8]) -> Vec<u8> {
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        let _ = enc.write_all(data);
        enc.finish().unwrap_or_default()
    }

    fn decode(codec: Codec, tile_pixels: usize, input: Vec<u8>) -> AsyncTiffResult<Vec<u8>> {
        BoundedDecoder { codec, tile_pixels }.decode_tile(
            Bytes::from(input),
            PhotometricInterpretation::BlackIsZero,
            None,
            1,
            8,
            None,
        )
    }

    #[test]
    fn deflate_roundtrip_exact_size() {
        let data: Vec<u8> = (0..4096u32).map(|i| (i % 251) as u8).collect();
        assert_eq!(
            decode(Codec::Deflate, 4096, deflate(&data)).ok(),
            Some(data)
        );
    }

    #[test]
    fn deflate_bomb_is_rejected() {
        // 1 MiB de ceros declarados como una tesela de 4096 bytes.
        let bomb = deflate(&vec![0u8; 1 << 20]);
        assert!(decode(Codec::Deflate, 4096, bomb).is_err());
    }

    #[test]
    fn corrupt_inputs_error_without_panic() {
        let garbage = vec![0xFFu8, 0x00, 0x13, 0x37, 0xAB, 0xCD, 0xEF, 0x01];
        for codec in [Codec::Deflate, Codec::Lzw, Codec::Zstd] {
            // Lo esencial: no hay panic. Un error es lo esperado.
            let r = decode(codec, 4096, garbage.clone());
            assert!(r.is_err() || r.is_ok_and(|v| v.len() <= 4096), "{codec:?}");
        }
    }

    #[test]
    fn lzw_roundtrip() {
        let data: Vec<u8> = (0..4096u32).map(|i| (i % 7) as u8).collect();
        let mut enc = weezl::encode::Encoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8);
        let compressed = enc.encode(&data).unwrap_or_default();
        assert_eq!(decode(Codec::Lzw, 4096, compressed).ok(), Some(data));
    }

    #[test]
    fn uncompressed_too_large_is_rejected() {
        assert!(decode(Codec::None, 16, vec![0u8; 17]).is_err());
    }

    #[test]
    fn zero_dimensions_are_rejected() {
        assert!(decode(Codec::None, 0, vec![]).is_err());
    }
}
