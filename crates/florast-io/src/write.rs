// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Escritura de COG en streaming, como [`BlockSink`], con escritura atómica.
//!
//! Estructura del archivo (la que exige `validate_cloud_optimized_geotiff.py`
//! de GDAL):
//!
//! ```text
//! cabecera TIFF/BigTIFF
//! cabecera fantasma "GDAL_STRUCTURAL_METADATA_SIZE=…" (LAYOUT=IFDS_BEFORE_DATA, BLOCK_ORDER=ROW_MAJOR)
//! IFD + valores fuera de línea (TileOffsets/TileByteCounts con ceros provisionales)
//! teselas en orden fila-mayor
//! ```
//!
//! Al confirmar se reescriben TileOffsets/TileByteCounts, se sincroniza el
//! archivo y se renombra el temporal al destino. Si el escritor se descarta
//! sin confirmar, el temporal se elimina: nunca queda un archivo a medio
//! escribir con el nombre final.
//!
//! Pendiente (deuda): overviews internas y predictor de punto flotante (3).

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use florast_core::{
    Block, BlockEncoder, BlockSink, CancelToken, ChunkGrid, Crs, DType, Element, FloRastError,
    RasterSpec, Result, Window, with_block,
};

/// Compresión de teselas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    /// Sin compresión.
    None,
    /// Deflate (zlib) con el nivel indicado (0–9).
    Deflate {
        /// Nivel 0–9.
        level: u32,
    },
}

/// Opciones de escritura COG.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CogOptions {
    /// Lado de las teselas (múltiplo de 16, exigido por TIFF).
    pub tile_size: usize,
    /// Compresión.
    pub compression: Compression,
    /// Predictor horizontal para tipos enteros.
    pub predictor: bool,
}

impl Default for CogOptions {
    fn default() -> Self {
        Self {
            tile_size: 512,
            compression: Compression::Deflate { level: 6 },
            predictor: true,
        }
    }
}

// Tipos de campo TIFF.
const ASCII: u16 = 2;
const SHORT: u16 = 3;
const LONG: u16 = 4;
const DOUBLE: u16 = 12;
const LONG8: u16 = 16;

struct Entry {
    tag: u16,
    typ: u16,
    count: u64,
    data: Vec<u8>,
}

fn shorts(tag: u16, v: &[u16]) -> Entry {
    Entry {
        tag,
        typ: SHORT,
        count: v.len() as u64,
        data: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
    }
}
fn longs(tag: u16, v: &[u32]) -> Entry {
    Entry {
        tag,
        typ: LONG,
        count: v.len() as u64,
        data: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
    }
}
fn doubles(tag: u16, v: &[f64]) -> Entry {
    Entry {
        tag,
        typ: DOUBLE,
        count: v.len() as u64,
        data: v.iter().flat_map(|x| x.to_le_bytes()).collect(),
    }
}

/// Serializa una IFD en `ifd_pos`. Devuelve los bytes (IFD + valores fuera
/// de línea) y la posición absoluta de los datos de cada entrada.
fn layout_ifd(entries: &[Entry], ifd_pos: u64, big: bool) -> (Vec<u8>, Vec<u64>) {
    let (count_len, entry_len, next_len, inline_cap) =
        if big { (8, 20, 8, 8) } else { (2, 12, 4, 4) };
    let ifd_len = (count_len + entries.len() * entry_len + next_len) as u64;
    let mut ifd = Vec::with_capacity(ifd_len as usize);
    let mut ext: Vec<u8> = Vec::new();
    let mut positions = Vec::with_capacity(entries.len());
    let ext_start = ifd_pos + ifd_len;
    if big {
        ifd.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    } else {
        ifd.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    }
    for e in entries {
        ifd.extend_from_slice(&e.tag.to_le_bytes());
        ifd.extend_from_slice(&e.typ.to_le_bytes());
        if big {
            ifd.extend_from_slice(&e.count.to_le_bytes());
        } else {
            ifd.extend_from_slice(&(e.count as u32).to_le_bytes());
        }
        if e.data.len() <= inline_cap {
            positions.push(ifd_pos + ifd.len() as u64);
            let mut v = e.data.clone();
            v.resize(inline_cap, 0);
            ifd.extend_from_slice(&v);
        } else {
            if ext.len() % 2 == 1 {
                ext.push(0);
            }
            let pos = ext_start + ext.len() as u64;
            positions.push(pos);
            if big {
                ifd.extend_from_slice(&pos.to_le_bytes());
            } else {
                ifd.extend_from_slice(&(pos as u32).to_le_bytes());
            }
            ext.extend_from_slice(&e.data);
        }
    }
    ifd.extend_from_slice(&vec![0u8; next_len]); // sin IFD siguiente
    ifd.extend_from_slice(&ext);
    (ifd, positions)
}

fn geokeys(crs: Crs) -> Result<Vec<u16>> {
    // Encabezado: versión 1, revisión 1.0, número de claves.
    let mut keys: Vec<[u16; 4]> = vec![[1025, 0, 1, 1]]; // GTRasterTypeGeoKey = PixelIsArea
    if let Crs::Epsg(code) = crs {
        let code16 = u16::try_from(code).map_err(|_| FloRastError::Unsupported {
            what: format!("EPSG:{code} en GeoKeys (no cabe en 16 bits)"),
            suggestion: "Use un CRS con código EPSG menor a 65536.".into(),
        })?;
        // Heurística documentada: los CRS geográficos EPSG están en 4000–4999.
        // La Fase 4 usará el registro EPSG de proj-core para decidirlo.
        if (4000..5000).contains(&code) {
            keys.push([1024, 0, 1, 2]); // GTModelTypeGeoKey = geográfico
            keys.push([2048, 0, 1, code16]); // GeographicTypeGeoKey
        } else {
            keys.push([1024, 0, 1, 1]); // GTModelTypeGeoKey = proyectado
            keys.push([3072, 0, 1, code16]); // ProjectedCSTypeGeoKey
        }
    }
    keys.sort_by_key(|k| k[0]);
    let mut out = vec![1, 1, 0, keys.len() as u16];
    out.extend(keys.iter().flatten());
    Ok(out)
}

fn format_nodata(v: f64) -> String {
    if v.is_nan() {
        "nan".into()
    } else if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{v:.0}")
    } else {
        format!("{v}")
    }
}

/// XML `GDAL_METADATA` con la escala y el desplazamiento de las bandas, o
/// `None` si ninguna los tiene (lo inverso de
/// [`crate::read::parse_gdal_scale_offset`]).
fn gdal_metadata(spec: &RasterSpec) -> Option<String> {
    let mut x = String::new();
    for (b, so) in spec.scale_offset.iter().enumerate() {
        if so.offset != 0.0 || so.scale != 1.0 {
            for (name, role, v) in [
                ("OFFSET", "offset", so.offset),
                ("SCALE", "scale", so.scale),
            ] {
                x.push_str(&format!(
                    "  <Item name=\"{name}\" sample=\"{b}\" role=\"{role}\">{v}</Item>\n"
                ));
            }
        }
    }
    (!x.is_empty()).then(|| format!("<GDALMetadata>\n{x}</GDALMetadata>"))
}

/// Codificador de teselas COG.
#[derive(Debug, Clone)]
pub struct CogEncoder {
    tile: usize,
    bands: usize,
    dtype: DType,
    nodata: Option<f64>,
    compression: Compression,
    predictor: bool,
}

impl CogEncoder {
    fn encode_typed<T: Element>(
        &self,
        a: &ndarray::Array3<T>,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>> {
        let (bands, rows, cols) = a.dim();
        let t = self.tile;
        let fill = self.nodata.map(T::from_f64).unwrap_or_default();
        let n = t * t * bands;
        let mut px: Vec<T> = Vec::new();
        px.try_reserve_exact(n)
            .map_err(|_| FloRastError::OutOfMemory {
                needed: (n * std::mem::size_of::<T>()) as u64,
                context: format!(
                    "una tesela de salida ({} bytes): el sistema no pudo reservarlos",
                    n * std::mem::size_of::<T>()
                ),
            })?;
        px.resize(n, fill);
        // (banda, fila, col) → intercalado por píxel; relleno con nodata en los bordes.
        for r in 0..rows {
            for c in 0..cols {
                for b in 0..bands {
                    px[(r * t + c) * bands + b] = a[[b, r, c]];
                }
            }
        }
        if self.predictor_applies() {
            for r in 0..t {
                let row = &mut px[r * t * bands..(r + 1) * t * bands];
                for i in (bands..row.len()).rev() {
                    row[i] = row[i].wrapping_sub(row[i - bands]);
                }
            }
        }
        cancel.check()?;
        let mut raw = Vec::new();
        raw.try_reserve_exact(n * self.dtype.size_bytes())
            .map_err(|_| FloRastError::OutOfMemory {
                needed: (n * self.dtype.size_bytes()) as u64,
                context: format!(
                    "una tesela de salida ({} bytes): el sistema no pudo reservarlos",
                    n * self.dtype.size_bytes()
                ),
            })?;
        for v in px {
            v.write_le(&mut raw);
        }
        match self.compression {
            Compression::None => Ok(raw),
            Compression::Deflate { level } => {
                // Capacidad fija igual a la cota de zlib: el vector no crece
                // (no duplica su tamaño) durante la compresión.
                let bound = deflate_bound(raw.len());
                let mut dst = Vec::new();
                dst.try_reserve_exact(bound)
                    .map_err(|_| FloRastError::OutOfMemory {
                        needed: bound as u64,
                        context: format!(
                            "la compresión de una tesela de salida ({bound} bytes): \
                             el sistema no pudo reservarlos"
                        ),
                    })?;
                let mut enc =
                    flate2::write::ZlibEncoder::new(dst, flate2::Compression::new(level.min(9)));
                let mut out = enc
                    .write_all(&raw)
                    .and_then(|()| enc.finish())
                    .map_err(|e| FloRastError::internal(format!("compresión Deflate: {e}")))?;
                drop(raw);
                // Hasta escribirse, la tesela solo ocupa su tamaño comprimido.
                out.shrink_to_fit();
                Ok(out)
            }
        }
    }

    fn predictor_applies(&self) -> bool {
        self.predictor && !self.dtype.is_float()
    }
}

/// Cota de `compressBound` de zlib: tamaño máximo de la salida comprimida de
/// `n` bytes (incluye cabecera y suma de verificación).
fn deflate_bound(n: usize) -> usize {
    n + (n >> 12) + (n >> 14) + (n >> 25) + 13
}

/// Memoria del compresor Deflate (estado de miniz_oxide y buffer interno de
/// flate2), cota medida en `tests/cog.rs::encoder_cost_bounds_real_allocations`.
const DEFLATE_STATE_BYTES: u64 = 512 * 1024;

impl BlockEncoder for CogEncoder {
    fn encode(&self, block: &Block, cancel: &CancelToken) -> Result<Vec<u8>> {
        block.check_shape(self.bands)?;
        if block.data.dtype() != self.dtype {
            return Err(FloRastError::internal(
                "tipo de bloque distinto al de la salida",
            ));
        }
        with_block!(&block.data, a => self.encode_typed(a, cancel))
    }

    fn cost(&self, _window: Window) -> u64 {
        // La tesela se rellena hasta su tamaño completo aunque el bloque sea de borde.
        let tile = (self.tile * self.tile * self.bands * self.dtype.size_bytes()) as u64;
        match self.compression {
            // píxeles intercalados + bytes en little-endian
            Compression::None => 2 * tile,
            // intercalados + bytes + salida de capacidad fija + estado del
            // compresor + copia transitoria al reducir la capacidad
            Compression::Deflate { .. } => {
                let bound = deflate_bound(tile as usize) as u64;
                2 * tile + 2 * bound + DEFLATE_STATE_BYTES
            }
        }
    }
}

/// Escritor COG. Escribe a un temporal en el mismo directorio y renombra al confirmar.
pub struct CogWriter {
    spec: RasterSpec,
    grid: ChunkGrid,
    encoder: Arc<CogEncoder>,
    final_path: PathBuf,
    tmp_path: PathBuf,
    file: Option<BufWriter<File>>,
    big: bool,
    pos: u64,
    next_index: usize,
    offsets: Vec<u64>,
    counts: Vec<u64>,
    offsets_pos: u64,
    counts_pos: u64,
    committed: bool,
}

impl std::fmt::Debug for CogWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CogWriter")
            .field("final_path", &self.final_path)
            .field("tmp_path", &self.tmp_path)
            .field("next_index", &self.next_index)
            .finish()
    }
}

fn tmp_path_for(final_path: &Path) -> Result<PathBuf> {
    let name = final_path.file_name().ok_or_else(|| {
        FloRastError::InvalidInput(format!(
            "ruta de salida sin nombre: {}",
            final_path.display()
        ))
    })?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let tmp = format!(
        ".{}.florast-tmp-{}-{nanos}",
        name.to_string_lossy(),
        std::process::id()
    );
    Ok(final_path.with_file_name(tmp))
}

impl CogWriter {
    /// Crea el archivo temporal y escribe la cabecera. Falla de inmediato si
    /// el destino no es escribible (antes de procesar nada).
    pub fn create(path: impl AsRef<Path>, spec: RasterSpec, opts: CogOptions) -> Result<Self> {
        spec.validate()?;
        let t = opts.tile_size;
        if t == 0 || !t.is_multiple_of(16) || t > 4096 {
            return Err(FloRastError::InvalidInput(format!(
                "tamaño de tesela {t}: debe ser múltiplo de 16 y como máximo 4096"
            )));
        }
        if !spec.transform.is_north_up() {
            return Err(FloRastError::Unsupported {
                what: "escritura de grillas rotadas".into(),
                suggestion: "Reproyecte a una grilla orientada al norte.".into(),
            });
        }
        let final_path =
            std::path::absolute(path.as_ref()).map_err(|e| FloRastError::io(path.as_ref(), e))?;
        let grid = ChunkGrid::new(spec.width, spec.height, t, t)?;
        let n = grid.len();
        let tile_bytes = (t * t * spec.bands * spec.dtype.size_bytes()) as u64;
        let worst = n as u64 * (tile_bytes + tile_bytes / 100 + 1024) + (1 << 20);
        let big = worst > u64::from(u32::MAX);

        // Entradas en orden creciente de etiqueta.
        let bands16 = u16::try_from(spec.bands)
            .map_err(|_| FloRastError::InvalidInput("demasiadas bandas".into()))?;
        let bits = (spec.dtype.size_bytes() * 8) as u16;
        let sample_format = if spec.dtype.is_float() {
            3
        } else if spec.dtype.is_signed_int() {
            2
        } else {
            1
        };
        let encoder = CogEncoder {
            tile: t,
            bands: spec.bands,
            dtype: spec.dtype,
            nodata: spec.nodata,
            compression: opts.compression,
            predictor: opts.predictor,
        };
        let a = spec.transform.0;
        let mut entries = vec![
            longs(256, &[spec.width as u32]),
            longs(257, &[spec.height as u32]),
            shorts(258, &vec![bits; spec.bands]),
            shorts(
                259,
                &[if opts.compression == Compression::None {
                    1
                } else {
                    8
                }],
            ),
            shorts(262, &[1]), // MinIsBlack
            shorts(277, &[bands16]),
            shorts(284, &[1]), // Chunky
        ];
        if encoder.predictor_applies() {
            entries.push(shorts(317, &[2]));
        }
        entries.push(longs(322, &[t as u32]));
        entries.push(longs(323, &[t as u32]));
        let zeros = if big {
            vec![0u8; 8 * n]
        } else {
            vec![0u8; 4 * n]
        };
        let off_typ = if big { LONG8 } else { LONG };
        entries.push(Entry {
            tag: 324,
            typ: off_typ,
            count: n as u64,
            data: zeros.clone(),
        });
        entries.push(Entry {
            tag: 325,
            typ: off_typ,
            count: n as u64,
            data: zeros,
        });
        if spec.bands > 1 {
            entries.push(shorts(338, &vec![0; spec.bands - 1])); // ExtraSamples: sin especificar
        }
        entries.push(shorts(339, &vec![sample_format; spec.bands]));
        entries.push(doubles(33550, &[a[1], a[5].abs(), 0.0]));
        entries.push(doubles(33922, &[0.0, 0.0, 0.0, a[0], a[3], 0.0]));
        entries.push(shorts(34735, &geokeys(spec.crs)?));
        if let Some(xml) = gdal_metadata(&spec) {
            let mut s = xml.into_bytes();
            s.push(0);
            entries.push(Entry {
                tag: 42112,
                typ: ASCII,
                count: s.len() as u64,
                data: s,
            });
        }
        if let Some(nd) = spec.nodata {
            let mut s = format_nodata(nd).into_bytes();
            s.push(0);
            entries.push(Entry {
                tag: 42113,
                typ: ASCII,
                count: s.len() as u64,
                data: s,
            });
        }

        let mut header: Vec<u8> = Vec::new();
        header.extend_from_slice(b"II");
        if big {
            header.extend_from_slice(&43u16.to_le_bytes());
            header.extend_from_slice(&8u16.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes());
            header.extend_from_slice(&0u64.to_le_bytes()); // offset IFD, se fija abajo
        } else {
            header.extend_from_slice(&42u16.to_le_bytes());
            header.extend_from_slice(&0u32.to_le_bytes());
        }
        let body =
            "LAYOUT=IFDS_BEFORE_DATA\nBLOCK_ORDER=ROW_MAJOR\nKNOWN_INCOMPATIBLE_EDITION=NO\n";
        header.extend_from_slice(
            format!("GDAL_STRUCTURAL_METADATA_SIZE={:06} bytes\n", body.len()).as_bytes(),
        );
        header.extend_from_slice(body.as_bytes());
        if header.len() % 2 == 1 {
            header.push(0);
        }
        let ifd_pos = header.len() as u64;
        if big {
            header[8..16].copy_from_slice(&ifd_pos.to_le_bytes());
        } else {
            header[4..8].copy_from_slice(&(ifd_pos as u32).to_le_bytes());
        }
        let (ifd, positions) = layout_ifd(&entries, ifd_pos, big);
        let idx = |tag| entries.iter().position(|e| e.tag == tag);
        let (Some(io), Some(ic)) = (idx(324), idx(325)) else {
            return Err(FloRastError::internal("faltan TileOffsets/TileByteCounts"));
        };
        header.extend_from_slice(&ifd);
        if header.len() % 2 == 1 {
            header.push(0);
        }

        let tmp_path = tmp_path_for(&final_path)?;
        let file = File::create(&tmp_path).map_err(|e| FloRastError::io(&tmp_path, e))?;
        let mut w = Self {
            spec,
            grid,
            encoder: Arc::new(encoder),
            final_path,
            tmp_path,
            file: Some(BufWriter::with_capacity(1 << 20, file)),
            big,
            pos: 0,
            next_index: 0,
            offsets: Vec::with_capacity(n),
            counts: Vec::with_capacity(n),
            offsets_pos: positions[io],
            counts_pos: positions[ic],
            committed: false,
        };
        w.write_raw(&header)?;
        Ok(w)
    }

    fn write_raw(&mut self, bytes: &[u8]) -> Result<()> {
        let f = self
            .file
            .as_mut()
            .ok_or_else(|| FloRastError::internal("escritor cerrado"))?;
        f.write_all(bytes)
            .map_err(|e| FloRastError::io(&self.tmp_path, e))?;
        self.pos += bytes.len() as u64;
        Ok(())
    }

    /// Ruta del archivo temporal (para pruebas y diagnóstico).
    pub fn tmp_path(&self) -> &Path {
        &self.tmp_path
    }

    fn patch_array(
        f: &mut BufWriter<File>,
        pos: u64,
        values: &[u64],
        big: bool,
    ) -> std::io::Result<()> {
        f.seek(SeekFrom::Start(pos))?;
        let mut buf = Vec::with_capacity(values.len() * 8);
        for &v in values {
            if big {
                buf.extend_from_slice(&v.to_le_bytes());
            } else {
                buf.extend_from_slice(&(v as u32).to_le_bytes());
            }
        }
        f.write_all(&buf)
    }
}

impl BlockSink for CogWriter {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }

    fn grid(&self) -> ChunkGrid {
        self.grid
    }

    fn encoder(&self) -> Arc<dyn BlockEncoder> {
        Arc::clone(&self.encoder) as Arc<dyn BlockEncoder>
    }

    fn write(&mut self, index: usize, encoded: Vec<u8>) -> Result<()> {
        if index != self.next_index {
            return Err(FloRastError::internal(format!(
                "bloque {index} recibido fuera de orden (se esperaba {})",
                self.next_index
            )));
        }
        let offset = self.pos;
        let len = encoded.len() as u64;
        if !self.big && offset + len > u64::from(u32::MAX) {
            return Err(FloRastError::internal("la salida superó 4 GiB sin BigTIFF"));
        }
        self.write_raw(&encoded)?;
        self.offsets.push(offset);
        self.counts.push(len);
        self.next_index += 1;
        Ok(())
    }

    fn commit(mut self: Box<Self>) -> Result<PathBuf> {
        if self.next_index != self.grid.len() {
            return Err(FloRastError::internal(format!(
                "se escribieron {} de {} teselas",
                self.next_index,
                self.grid.len()
            )));
        }
        let mut f = self
            .file
            .take()
            .ok_or_else(|| FloRastError::internal("escritor cerrado"))?;
        let io = |e| FloRastError::io(&self.tmp_path, e);
        Self::patch_array(&mut f, self.offsets_pos, &self.offsets, self.big).map_err(io)?;
        Self::patch_array(&mut f, self.counts_pos, &self.counts, self.big).map_err(io)?;
        let file = f
            .into_inner()
            .map_err(|e| FloRastError::io(&self.tmp_path, e.into_error()))?;
        file.sync_all().map_err(io)?;
        drop(file);
        std::fs::rename(&self.tmp_path, &self.final_path).map_err(|e| {
            FloRastError::io(
                &self.final_path,
                std::io::Error::new(
                    e.kind(),
                    format!(
                        "no se pudo reemplazar el destino (¿está abierto en otra aplicación?): {e}"
                    ),
                ),
            )
        })?;
        self.committed = true;
        Ok(self.final_path.clone())
    }
}

impl Drop for CogWriter {
    fn drop(&mut self) {
        if !self.committed {
            drop(self.file.take());
            let _ = std::fs::remove_file(&self.tmp_path);
        }
    }
}
