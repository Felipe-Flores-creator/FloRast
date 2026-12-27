// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Lectura de COG como [`BlockSource`].
//!
//! - `plan` (hilo coordinador, sin E/S) busca en la caché del motor las
//!   teselas que tocan la ventana (cargadas o en carga por otro bloque) y
//!   calcula los rangos de bytes de las que faltan, ya agrupados: así el
//!   costo de memoria se conoce antes de leer.
//! - `start` (runtime de E/S) registra en la caché una carga compartida por
//!   cada tesela que falta: una sola petición agrupada para todas y, por
//!   tesela, la descompresión en el pool de cómputo con los decodificadores
//!   acotados de [`crate::decode`]. Luego espera todas las teselas.
//! - `decode` (pool de cómputo) copia la parte útil de cada tesela al bloque.
//!
//! Un GeoTIFF por franjas se lee igual: cada franja es una tesela del ancho
//! de la imagen.

use std::sync::Arc;

use async_tiff::decoder::DecoderRegistry;
use async_tiff::metadata::TiffMetadataReader;
use async_tiff::metadata::cache::ReadaheadMetadataCache;
use async_tiff::reader::ObjectReader;
use async_tiff::tags::{
    ExtraSamples, PhotometricInterpretation, PlanarConfiguration, SampleFormat,
};
use async_tiff::{TIFF, Tile, TypedArray};
use florast_core::panic::panic_message;
use florast_core::{
    Affine, BlockData, BlockSource, CachedTile, CancelToken, ComputePool, Crs, DType, Element,
    Fetched, FloRastError, MemoryBudget, RasterSpec, ReadCost, ReadPlan, Reservation, Result,
    ScaleOffset, SourceCtx, TileCache, TileFuture, TileKey, Window, await_tile, next_source_id,
    share_tile,
};
use futures::FutureExt;
use futures::future::{BoxFuture, try_join_all};
use std::panic::AssertUnwindSafe;

use crate::decode::bounded_registry;
use crate::guard::{GuardedReader, IoStats, MAX_REQUEST_BYTES, RetryPolicy};
use crate::store::{Location, StoreOptions, resolve, store_error, tiff_error};

/// Filas por lectura de una imagen sin comprimir guardada en una sola franja.
const SPLIT_ROWS: u32 = 64;

/// Mayor franja (descomprimida) que se lee: cada una se carga entera, así que
/// una imagen comprimida en una sola franja no se puede leer por partes.
const MAX_STRIP_BYTES: u64 = 32 << 20;

fn corrupt_from_panic(url: &str, what: &str, p: &(dyn std::any::Any + Send)) -> FloRastError {
    FloRastError::CorruptFile {
        url: url.to_owned(),
        detail: format!("{what} ({})", panic_message(p)),
    }
}

/// Elemento que puede extraerse de un `TypedArray` de `async-tiff`.
trait TiffElement: Element {
    fn take(t: TypedArray) -> Option<Vec<Self>>;
}

macro_rules! tiff_element {
    ($t:ty, $v:ident) => {
        impl TiffElement for $t {
            fn take(t: TypedArray) -> Option<Vec<Self>> {
                match t {
                    TypedArray::$v(v) => Some(v),
                    _ => None,
                }
            }
        }
    };
}
tiff_element!(u8, UInt8);
tiff_element!(u16, UInt16);
tiff_element!(i16, Int16);
tiff_element!(u32, UInt32);
tiff_element!(i32, Int32);
tiff_element!(f32, Float32);
tiff_element!(f64, Float64);

struct Inner {
    /// Identificador para la caché de teselas.
    id: u64,
    loc: Location,
    reader: GuardedReader,
    tiff: Arc<TIFF>,
    ifd: usize,
    full_width: usize,
    full_height: usize,
    tile_width: usize,
    tile_height: usize,
    /// Cada "tesela" es una franja del ancho de la imagen.
    stripped: bool,
    samples: usize,
    dtype: DType,
    registry: DecoderRegistry,
}

/// Un COG abierto (solo se leyeron las cabeceras).
#[derive(Clone)]
pub struct CogSource {
    inner: Arc<Inner>,
    /// Subventana expuesta (toda la imagen por defecto).
    view: Window,
    spec: RasterSpec,
}

impl std::fmt::Debug for CogSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CogSource")
            .field("url", &self.inner.loc.url)
            .field("view", &self.view)
            .field("spec", &self.spec)
            .finish()
    }
}

fn dtype_of(bits: u16, fmt: SampleFormat) -> Option<DType> {
    Some(match (fmt, bits) {
        (SampleFormat::Uint, 8) => DType::U8,
        (SampleFormat::Uint, 16) => DType::U16,
        (SampleFormat::Int, 16) => DType::I16,
        (SampleFormat::Uint, 32) => DType::U32,
        (SampleFormat::Int, 32) => DType::I32,
        (SampleFormat::Float, 32) => DType::F32,
        (SampleFormat::Float, 64) => DType::F64,
        _ => return None,
    })
}

/// Extrae `SCALE`/`OFFSET` de la banda `band` del XML `GDAL_METADATA`.
///
/// Formato que escribe GDAL:
/// `<Item name="SCALE" sample="0" role="scale">0.0001</Item>`.
pub fn parse_gdal_scale_offset(xml: &str, band: usize) -> ScaleOffset {
    let mut so = ScaleOffset::default();
    for item in xml.split("<Item").skip(1) {
        let Some((attrs, rest)) = item.split_once('>') else {
            continue;
        };
        let Some((value, _)) = rest.split_once("</Item>") else {
            continue;
        };
        let attr = |name: &str| -> Option<&str> {
            let key = format!("{name}=\"");
            let start = attrs.find(&key)? + key.len();
            attrs[start..].split('"').next()
        };
        if attr("sample").and_then(|s| s.parse::<usize>().ok()) != Some(band) {
            continue;
        }
        let Ok(v) = value.trim().parse::<f64>() else {
            continue;
        };
        match attr("role") {
            Some("scale") => so.scale = v,
            Some("offset") => so.offset = v,
            _ => {}
        }
    }
    so
}

impl CogSource {
    /// Abre un COG (URL `http(s)://`, `file://` o ruta local) y lee sus cabeceras.
    pub async fn open(url: &str, opts: &StoreOptions) -> Result<Self> {
        let loc = resolve(url, opts)?;
        let err = |e| tiff_error(&loc.url, loc.remote, e);
        // Tamaño real del archivo: acota todas las lecturas (ver `guard`).
        let size = match object_store::ObjectStoreExt::head(&*loc.store, &loc.path).await {
            Ok(meta) => Some(meta.size),
            Err(object_store::Error::NotFound { .. }) => {
                return Err(FloRastError::NotFound {
                    url: loc.url.clone(),
                });
            }
            Err(e) if !loc.remote => return Err(store_error(&loc.url, loc.remote, e)),
            Err(_) => None, // algunos servidores HTTP no admiten HEAD: queda el tope por petición
        };
        let reader = GuardedReader::new(
            ObjectReader::new(Arc::clone(&loc.store), loc.path.clone()),
            size,
            opts.coalesce_gap,
            if loc.remote {
                RetryPolicy {
                    max_retries: opts.max_retries,
                    retry_timeout: opts.retry_timeout,
                }
            } else {
                RetryPolicy::NONE
            },
        );
        let cache = ReadaheadMetadataCache::new(reader.clone());
        // async-tiff tiene `expect` e índices sin verificar: con un archivo
        // corrupto puede hacer panic. Se convierte en un error de archivo.
        let parsed = AssertUnwindSafe(async {
            let mut meta = TiffMetadataReader::try_open(&cache).await?;
            let mut ifds = meta.read_all_ifds(&cache).await?;
            for d in &mut ifds {
                d.strips_to_tiles(SPLIT_ROWS);
            }
            Ok::<_, async_tiff::error::AsyncTiffError>(TIFF::new(ifds, meta.endianness()))
        })
        .catch_unwind()
        .await
        .map_err(|p| corrupt_from_panic(&loc.url, "cabecera TIFF malformada", &*p))?;
        let tiff = parsed.map_err(err)?;
        let from = std::panic::catch_unwind(AssertUnwindSafe(|| {
            Self::from_parts(loc.clone(), reader, Arc::new(tiff), 0)
        }));
        from.map_err(|p| corrupt_from_panic(&loc.url, "cabecera TIFF malformada", &*p))?
    }

    fn from_parts(loc: Location, reader: GuardedReader, tiff: Arc<TIFF>, ifd: usize) -> Result<Self> {
        let corrupt = |d: String| FloRastError::CorruptFile {
            url: loc.url.clone(),
            detail: d,
        };
        let unsupported = |what: String| FloRastError::Unsupported {
            what: format!("{what} en '{}'", loc.url),
            suggestion: "Convierta el archivo a COG estándar (p. ej. `gdal_translate -of COG`)."
                .into(),
        };
        let d = tiff
            .ifds()
            .get(ifd)
            .ok_or_else(|| corrupt("el archivo no contiene imágenes".into()))?;
        let (tw, th) = match (d.tile_width(), d.tile_height()) {
            (Some(w), Some(h)) if w > 0 && h > 0 => (w as usize, h as usize),
            _ => return Err(unsupported("imagen sin teselas ni franjas".into())),
        };
        let (w, h) = (d.image_width() as usize, d.image_height() as usize);
        if w == 0 || h == 0 {
            return Err(corrupt("dimensiones cero".into()));
        }
        let compression = d.compression();
        if !crate::decode::is_supported(compression) {
            return Err(FloRastError::Unsupported {
                what: format!("compresión {compression:?} en '{}'", loc.url),
                suggestion: "FloRast lee GeoTIFF sin compresión o con Deflate, LZW, ZSTD o \
                             JPEG. Convierta el archivo, p. ej. `gdal_translate -co COMPRESS=DEFLATE`."
                    .into(),
            });
        }
        let jpeg = compression == async_tiff::tags::Compression::ModernJPEG;
        if !jpeg && d.photometric_interpretation() == PhotometricInterpretation::YCbCr {
            return Err(unsupported("colores YCbCr sin compresión JPEG".into()));
        }
        let samples = usize::from(d.samples_per_pixel());
        if samples == 0 {
            return Err(corrupt("cero muestras por píxel".into()));
        }
        if samples > 1 && d.planar_configuration() == PlanarConfiguration::Planar {
            return Err(unsupported("configuración planar con varias bandas".into()));
        }
        let bits = d.bits_per_sample();
        let fmts = d.sample_format();
        let bits0 = *bits
            .first()
            .ok_or_else(|| corrupt("falta BitsPerSample".into()))?;
        let fmt0 = fmts.first().copied().unwrap_or(SampleFormat::Uint);
        if bits.iter().any(|&b| b != bits0) || fmts.iter().any(|&f| f != fmt0) {
            return Err(unsupported("bandas con tipos distintos".into()));
        }
        let dtype = dtype_of(bits0, fmt0)
            .ok_or_else(|| unsupported(format!("tipo de dato {fmt0:?} de {bits0} bits")))?;
        if jpeg && dtype != DType::U8 {
            return Err(unsupported(format!(
                "JPEG de {bits0} bits (solo se lee JPEG de 8 bits)"
            )));
        }
        // Una tesela declarada absurda (cabecera corrupta) se rechaza antes de
        // que ninguna capa intente reservar su tamaño.
        let tile_bytes = (tw as u64)
            .saturating_mul(th as u64)
            .saturating_mul(samples as u64)
            .saturating_mul(dtype.size_bytes() as u64);
        if tile_bytes > MAX_STRIP_BYTES && d.is_stripped() {
            return Err(unsupported(format!(
                "franjas de {tw}×{th} píxeles ({} MiB), que no se pueden leer por partes,",
                tile_bytes >> 20
            )));
        }
        if tile_bytes > MAX_REQUEST_BYTES {
            return Err(corrupt(format!(
                "tesela declarada de {tw}×{th}×{samples} ({tile_bytes} bytes) supera el máximo admitido"
            )));
        }

        // Georreferencia (solo grillas orientadas al norte en esta fase).
        let geo = d.geo_key_directory();
        let (transform, crs) = match (d.model_pixel_scale(), d.model_tiepoint()) {
            (Some(s), Some(t)) if s.len() >= 2 && t.len() >= 6 => {
                let (sx, sy) = (s[0], s[1]);
                let mut ox = t[3] - t[0] * sx;
                let mut oy = t[4] + t[1] * sy;
                // PixelIsPoint: el valor se refiere al centro del píxel.
                if geo.and_then(|g| g.raster_type) == Some(2) {
                    ox -= 0.5 * sx;
                    oy += 0.5 * sy;
                }
                let code = geo.and_then(|g| g.projected_type.or(g.geographic_type));
                let crs = match code {
                    Some(c) if c != 0 && c != 32767 => Crs::Epsg(u32::from(c)),
                    _ => Crs::Unknown,
                };
                (Affine::north_up(ox, oy, sx, sy), crs)
            }
            _ => (Affine([0.0, 1.0, 0.0, 0.0, 0.0, -1.0]), Crs::Unknown),
        };
        let nodata = d
            .gdal_nodata()
            .map(|s| s.trim_matches(|c: char| c == '\0' || c.is_whitespace()))
            .and_then(|s| {
                if s.eq_ignore_ascii_case("nan") {
                    Some(f64::NAN)
                } else {
                    s.parse().ok()
                }
            });
        let scale_offset = (0..samples)
            .map(|b| {
                d.gdal_metadata()
                    .map(|x| parse_gdal_scale_offset(x, b))
                    .unwrap_or_default()
            })
            .collect();
        let spec = RasterSpec {
            width: w,
            height: h,
            bands: samples,
            dtype,
            nodata,
            transform,
            crs,
            scale_offset,
        };
        spec.validate()?;
        let registry = bounded_registry(tw as u32, th as u32);
        let stripped = d.is_stripped();
        Ok(Self {
            inner: Arc::new(Inner {
                id: next_source_id(),
                loc,
                reader,
                tiff,
                ifd,
                full_width: w,
                full_height: h,
                tile_width: tw,
                tile_height: th,
                stripped,
                samples,
                dtype,
                registry,
            }),
            view: Window::new(0, 0, w, h),
            spec,
        })
    }

    /// URL o ruta de origen.
    pub fn url(&self) -> &str {
        &self.inner.loc.url
    }

    /// Tamaño de tesela interna (ancho, alto).
    pub fn tile_size(&self) -> (usize, usize) {
        (self.inner.tile_width, self.inner.tile_height)
    }

    /// Contadores de E/S (peticiones y bytes leídos) de este archivo.
    pub fn io_stats(&self) -> &Arc<IoStats> {
        self.inner.reader.stats()
    }

    /// La misma fuente con otro valor sin dato declarado.
    pub fn with_nodata(mut self, nodata: Option<f64>) -> Self {
        self.spec.nodata = nodata;
        self
    }

    /// Banda (desde 0) que el archivo declara como canal alfa (`ExtraSamples`
    /// 1 o 2): donde vale 0, el píxel es transparente.
    pub fn alpha_band(&self) -> Option<usize> {
        let extra = self.ifd()?.extra_samples()?;
        let i = extra.iter().position(|e| {
            matches!(
                e,
                ExtraSamples::AssociatedAlpha | ExtraSamples::UnassociatedAlpha
            )
        })?;
        Some(self.inner.samples.checked_sub(extra.len())? + i)
    }

    /// `true` si el archivo trae una máscara de transparencia interna (una
    /// IFD con el bit 4 de `NewSubfileType`). FloRast todavía no la aplica.
    pub fn has_internal_mask(&self) -> bool {
        self.inner
            .tiff
            .ifds()
            .iter()
            .any(|d| d.new_subfile_type().is_some_and(|t| t & 4 != 0))
    }

    /// Cota de la memoria que ocupan las cabeceras de este archivo mientras
    /// está abierto (posición y tamaño de cada tesela de todas sus IFD).
    pub fn metadata_bytes(&self) -> u64 {
        let tables: usize = self
            .inner
            .tiff
            .ifds()
            .iter()
            .map(|d| {
                let n = |v: Option<&[u64]>| v.map_or(0, <[u64]>::len);
                // 16 por valor de 8: los vectores pueden tener capacidad sobrante.
                16 * (n(d.tile_offsets()) + n(d.tile_byte_counts())) + 2048
            })
            .sum();
        tables as u64 + 4096
    }

    fn ifd(&self) -> Option<&async_tiff::ImageFileDirectory> {
        self.inner.tiff.ifds().get(self.inner.ifd)
    }

    /// Número de IFD (resolución completa + overviews).
    pub fn ifd_count(&self) -> usize {
        self.inner.tiff.ifds().len()
    }

    /// Overviews del archivo (la misma imagen a menor resolución), de mayor a
    /// menor tamaño. No lee nada: usa las cabeceras ya cargadas. Se omiten las
    /// máscaras, las miniaturas con otras bandas u otra proporción y las que
    /// FloRast no sabe leer. Su georreferencia no es válida: solo sirven para
    /// mostrar la imagen.
    pub fn overviews(&self) -> Vec<Self> {
        let i = &self.inner;
        let (w, h) = (i.full_width as f64, i.full_height as f64);
        let mut out: Vec<Self> = i
            .tiff
            .ifds()
            .iter()
            .enumerate()
            .filter(|(k, d)| {
                *k != i.ifd
                    && d.new_subfile_type()
                        .is_some_and(|t| t & 1 != 0 && t & 4 == 0)
            })
            .filter_map(|(k, _)| {
                std::panic::catch_unwind(AssertUnwindSafe(|| {
                    Self::from_parts(i.loc.clone(), i.reader.clone(), Arc::clone(&i.tiff), k)
                }))
                .ok()?
                .ok()
            })
            .filter(|o| {
                let (ow, oh) = (o.spec.width as f64, o.spec.height as f64);
                o.inner.samples == i.samples
                    && o.inner.dtype == i.dtype
                    && ow < w
                    // El alto esperado, con el redondeo del que la escribió.
                    && (h * ow / w - oh).abs() <= 2.0
            })
            .map(|o| o.with_nodata(self.spec.nodata))
            .collect();
        out.sort_by_key(|o| std::cmp::Reverse(o.spec.width));
        out
    }

    /// Restringe la fuente a una subventana (la georreferencia se ajusta).
    pub fn with_window(&self, w: Window) -> Result<Self> {
        let full = Window::new(0, 0, self.view.width, self.view.height);
        if w.width == 0 || w.height == 0 || full.intersect(&w) != Some(w) {
            return Err(FloRastError::InvalidInput(format!(
                "la ventana {w:?} no cabe en el ráster de {}×{}",
                self.view.width, self.view.height
            )));
        }
        let mut spec = self.spec.clone();
        spec.width = w.width;
        spec.height = w.height;
        spec.transform = self.spec.transform.for_window(&w);
        Ok(Self {
            inner: Arc::clone(&self.inner),
            view: Window::new(
                self.view.col + w.col,
                self.view.row + w.row,
                w.width,
                w.height,
            ),
            spec,
        })
    }

    /// Lee y decodifica una ventana en el hilo actual (útil para pruebas y
    /// herramientas; el motor usa `fetch` + `decode` por separado).
    pub async fn read_window(&self, window: Window) -> Result<BlockData> {
        // Caché de tamaño 0 (no guarda nada) y cálculo en este mismo hilo.
        let budget = MemoryBudget::new(u64::MAX);
        let cache = TileCache::new(&budget, 0);
        let compute = ComputePool::inline();
        let plan = self.plan(
            window,
            &SourceCtx {
                cache: &cache,
                compute: &compute,
                budget: &budget,
            },
        )?;
        let load = budget
            .try_reserve(plan.cost().load)
            .ok_or_else(|| FloRastError::internal("presupuesto ilimitado agotado"))?;
        let f = plan.start(load).await?;
        f.decode(&CancelToken::new())
    }
}

impl Inner {
    fn tile_bytes(&self) -> u64 {
        (self.tile_width * self.tile_height * self.samples * self.dtype.size_bytes()) as u64
    }

    fn key(&self, x: usize, y: usize) -> TileKey {
        TileKey {
            source: self.id,
            tile: ((self.ifd as u64) << 48) | ((y as u64) << 24) | x as u64,
        }
    }
}

struct CogPlan {
    inner: Arc<Inner>,
    /// Ventana absoluta en la imagen completa.
    abs: Window,
    /// Teselas que ya están cargadas o en carga.
    existing: Vec<(usize, usize, TileFuture)>,
    /// Teselas a cargar.
    new: Vec<(usize, usize)>,
    fetch_bytes: u64,
    cache: Arc<TileCache>,
    compute: ComputePool,
}

struct CogFetched {
    inner: Arc<Inner>,
    abs: Window,
    tiles: Vec<(usize, usize, Arc<CachedTile>)>,
}

/// Bytes comprimidos de una carga agrupada, con la reserva que los cubre
/// hasta que se descomprime la última tesela.
struct Batch {
    tiles: Vec<Tile>,
    _reservation: Reservation,
}

type SharedBatch =
    futures::future::Shared<BoxFuture<'static, std::result::Result<Arc<Batch>, Arc<FloRastError>>>>;

impl BlockSource for CogSource {
    fn spec(&self) -> &RasterSpec {
        &self.spec
    }

    fn plan(&self, window: Window, ctx: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
        let inner = &self.inner;
        let view = self.view;
        let local = Window::new(0, 0, view.width, view.height);
        if window.width == 0 || window.height == 0 || local.intersect(&window) != Some(window) {
            return Err(FloRastError::internal(format!(
                "ventana {window:?} fuera del ráster {}×{}",
                view.width, view.height
            )));
        }
        let abs = Window::new(
            view.col + window.col,
            view.row + window.row,
            window.width,
            window.height,
        );
        let (tw, th) = (inner.tile_width, inner.tile_height);
        let (tx0, tx1) = (abs.col / tw, (abs.col + abs.width - 1) / tw);
        let (ty0, ty1) = (abs.row / th, (abs.row + abs.height - 1) / th);
        let mut existing = Vec::new();
        let mut new = Vec::new();
        for y in ty0..=ty1 {
            for x in tx0..=tx1 {
                match ctx.cache.get(inner.key(x, y)) {
                    Some(f) => existing.push((x, y, f)),
                    None => new.push((x, y)),
                }
            }
        }
        let fetch_bytes = if new.is_empty() {
            0
        } else {
            let ifd = inner
                .tiff
                .ifds()
                .get(inner.ifd)
                .ok_or_else(|| FloRastError::internal("IFD desaparecida"))?;
            // Índices de teselas de un archivo corrupto pueden hacer panic.
            let ranges = std::panic::catch_unwind(AssertUnwindSafe(|| ifd.tiles_byte_ranges(&new)))
                .map_err(|p| {
                    corrupt_from_panic(&inner.loc.url, "índice de teselas malformado", &*p)
                })?;
            let ranges = match ranges {
                Some(async_tiff::TilesByteRanges::Chunky(r)) => r,
                Some(_) => {
                    return Err(FloRastError::internal("configuración planar no soportada"));
                }
                None => {
                    return Err(FloRastError::CorruptFile {
                        url: inner.loc.url.clone(),
                        detail: "faltan los índices de teselas".into(),
                    });
                }
            };
            let merged = inner
                .reader
                .plan(&ranges)
                .map_err(|e| tiff_error(&inner.loc.url, inner.loc.remote, e))?;
            merged.iter().map(|r| r.end - r.start).sum()
        };
        Ok(Box::new(CogPlan {
            inner: Arc::clone(inner),
            abs,
            existing,
            new,
            fetch_bytes,
            cache: Arc::clone(ctx.cache),
            compute: ctx.compute.clone(),
        }))
    }
}

/// Memoria de descomprimir una tesela: la salida del descompresor (bytes) y
/// su conversión al tipo de dato, vivas a la vez.
fn tile_load_bytes(inner: &Inner) -> u64 {
    2 * inner.tile_bytes()
}

impl ReadPlan for CogPlan {
    fn cost(&self) -> ReadCost {
        let inner = &self.inner;
        ReadCost {
            load: self.fetch_bytes + self.new.len() as u64 * tile_load_bytes(inner),
            decoded: (self.abs.pixels() * inner.samples * inner.dtype.size_bytes()) as u64,
        }
    }

    fn start(
        self: Box<Self>,
        mut load: Reservation,
    ) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
        let CogPlan {
            inner,
            abs,
            existing,
            new,
            fetch_bytes,
            cache,
            compute,
        } = *self;
        let mut waits: Vec<(usize, usize, TileFuture)> = existing;
        let setup = (|| -> Result<()> {
            if new.is_empty() {
                return Ok(());
            }
            let batch_res = load.split(fetch_bytes)?;
            let batch: SharedBatch = {
                let inner = Arc::clone(&inner);
                let xy = new.clone();
                async move {
                    let ifd = inner
                        .tiff
                        .ifds()
                        .get(inner.ifd)
                        .ok_or_else(|| FloRastError::internal("IFD desaparecida"))?;
                    let tiles = AssertUnwindSafe(ifd.fetch_tiles(&xy, &inner.reader))
                        .catch_unwind()
                        .await
                        .map_err(|p| {
                            corrupt_from_panic(&inner.loc.url, "índice de teselas malformado", &*p)
                        })?
                        .map_err(|e| tiff_error(&inner.loc.url, inner.loc.remote, e))?;
                    Ok(Arc::new(Batch {
                        tiles,
                        _reservation: batch_res,
                    }))
                }
                .map(|r: Result<Arc<Batch>>| r.map_err(Arc::new))
                .boxed()
                .shared()
            };
            for (i, &(x, y)) in new.iter().enumerate() {
                let tile_res = load.split(tile_load_bytes(&inner))?;
                let (inner2, batch, compute) = (Arc::clone(&inner), batch.clone(), compute.clone());
                let fut = share_tile(
                    async move {
                        let b = batch.await.map_err(|e| e.duplicate())?;
                        compute
                            .run(move || decode_tile(&inner2, &b, i, tile_res))
                            .await
                    }
                    .boxed(),
                );
                cache.insert(inner.key(x, y), fut.clone(), inner.tile_bytes());
                waits.push((x, y, fut));
            }
            Ok(())
        })();
        Box::pin(async move {
            setup?;
            let tiles = try_join_all(
                waits
                    .into_iter()
                    .map(|(x, y, f)| async move { await_tile(f).await.map(|t| (x, y, t)) }),
            )
            .await?;
            Ok(Box::new(CogFetched { inner, abs, tiles }) as Box<dyn Fetched>)
        })
    }
}

/// Descomprime la tesela `i` de una carga agrupada (en el pool de cómputo).
fn decode_tile(
    inner: &Inner,
    batch: &Batch,
    i: usize,
    res: Reservation,
) -> Result<Arc<CachedTile>> {
    let url = &inner.loc.url;
    let corrupt = |d: String| FloRastError::CorruptFile {
        url: url.clone(),
        detail: d,
    };
    let tile = batch
        .tiles
        .get(i)
        .cloned()
        .ok_or_else(|| FloRastError::internal("tesela ausente en la carga"))?;
    let (tx, ty) = (tile.x(), tile.y());
    let array = std::panic::catch_unwind(AssertUnwindSafe(|| tile.decode(&inner.registry)))
        .map_err(|p| corrupt_from_panic(url, &format!("tesela ({tx}, {ty}) malformada"), &*p))?
        .map_err(|e| tiff_error(url, inner.loc.remote, e))?;
    let (data, shape, _) = array.into_inner();
    let (tw, spp) = (inner.tile_width, inner.samples);
    // La última franja de un archivo por franjas no trae relleno.
    let th = if inner.stripped {
        let start = ty.saturating_mul(inner.tile_height);
        inner
            .tile_height
            .min(inner.full_height.saturating_sub(start))
    } else {
        inner.tile_height
    };
    if shape != [th, tw, spp] {
        return Err(corrupt(format!(
            "tesela ({tx}, {ty}) con forma {shape:?}, se esperaba [{th}, {tw}, {spp}]"
        )));
    }
    fn wrap<T: TiffElement + Send + Sync + 'static>(
        data: TypedArray,
        n: usize,
        mut res: Reservation,
        corrupt: impl Fn(String) -> FloRastError,
    ) -> Result<Arc<CachedTile>> {
        let v = T::take(data).ok_or_else(|| corrupt("tipo de dato de tesela inesperado".into()))?;
        if v.len() != n {
            return Err(corrupt(format!(
                "tesela de {} valores, se esperaban {n}",
                v.len()
            )));
        }
        // Terminada la descompresión, la tesela solo ocupa su versión tipada.
        res.shrink_to((v.capacity() * std::mem::size_of::<T>()) as u64);
        Ok(Arc::new(CachedTile::new(v, res)))
    }
    let n = tw * th * spp;
    match inner.dtype {
        DType::U8 => wrap::<u8>(data, n, res, corrupt),
        DType::U16 => wrap::<u16>(data, n, res, corrupt),
        DType::I16 => wrap::<i16>(data, n, res, corrupt),
        DType::U32 => wrap::<u32>(data, n, res, corrupt),
        DType::I32 => wrap::<i32>(data, n, res, corrupt),
        DType::F32 => wrap::<f32>(data, n, res, corrupt),
        DType::F64 => wrap::<f64>(data, n, res, corrupt),
    }
}

impl Fetched for CogFetched {
    fn decode(self: Box<Self>, cancel: &CancelToken) -> Result<BlockData> {
        match self.inner.dtype {
            DType::U8 => self.decode_as::<u8>(cancel),
            DType::U16 => self.decode_as::<u16>(cancel),
            DType::I16 => self.decode_as::<i16>(cancel),
            DType::U32 => self.decode_as::<u32>(cancel),
            DType::I32 => self.decode_as::<i32>(cancel),
            DType::F32 => self.decode_as::<f32>(cancel),
            DType::F64 => self.decode_as::<f64>(cancel),
        }
    }
}

impl CogFetched {
    fn decode_as<T: TiffElement + Send + Sync + 'static>(
        self,
        cancel: &CancelToken,
    ) -> Result<BlockData> {
        let inner = &self.inner;
        let (tw, th, spp) = (inner.tile_width, inner.tile_height, inner.samples);
        let abs = self.abs;
        let mut out = BlockData::try_filled::<T>(spp, abs.height, abs.width, T::default())?;
        let mut view =
            T::view_mut(&mut out).ok_or_else(|| FloRastError::internal("tipo de bloque"))?;
        let image = Window::new(0, 0, inner.full_width, inner.full_height);
        for (x, y, tile) in &self.tiles {
            cancel.check()?;
            let (x, y) = (*x, *y);
            let v = tile
                .get::<Vec<T>>()
                .ok_or_else(|| FloRastError::internal("tesela en caché de otro tipo"))?;
            let tile_win = Window::new(x * tw, y * th, tw, th);
            // Recorta al área válida de la imagen (las teselas de borde traen relleno).
            let tile_valid =
                tile_win
                    .intersect(&image)
                    .ok_or_else(|| FloRastError::CorruptFile {
                        url: inner.loc.url.clone(),
                        detail: format!("tesela ({x}, {y}) fuera de la imagen"),
                    })?;
            let Some(part) = tile_valid.intersect(&abs) else {
                continue;
            };
            for r in part.row..part.row + part.height {
                let src_row = (r - tile_win.row) * tw;
                let dst_r = r - abs.row;
                for c in part.col..part.col + part.width {
                    let base = (src_row + (c - tile_win.col)) * spp;
                    let dst_c = c - abs.col;
                    for b in 0..spp {
                        view[[b, dst_r, dst_c]] = v[base + b];
                    }
                }
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_gdal_scale_offset() {
        let xml = r#"<GDALMetadata>
  <Item name="OFFSET" sample="0" role="offset">-0.1</Item>
  <Item name="SCALE" sample="0" role="scale">0.0001</Item>
  <Item name="SCALE" sample="1" role="scale">2</Item>
</GDALMetadata>"#;
        assert_eq!(
            parse_gdal_scale_offset(xml, 0),
            ScaleOffset {
                scale: 0.0001,
                offset: -0.1
            }
        );
        assert_eq!(
            parse_gdal_scale_offset(xml, 1),
            ScaleOffset {
                scale: 2.0,
                offset: 0.0
            }
        );
        assert_eq!(parse_gdal_scale_offset(xml, 2), ScaleOffset::default());
        assert_eq!(
            parse_gdal_scale_offset("basura <Item", 0),
            ScaleOffset::default()
        );
    }
}
