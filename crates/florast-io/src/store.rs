// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Resolución de ubicaciones (HTTP(S) o disco local) a un `ObjectStore`,
//! con reintentos y tiempos de espera explícitos.

use std::sync::Arc;
use std::time::Duration;

use florast_core::{FloRastError, Result};
use object_store::http::HttpBuilder;
use object_store::local::LocalFileSystem;
use object_store::path::Path;
use object_store::{BackoffConfig, ClientOptions, ObjectStore, RetryConfig};

/// Política de red.
#[derive(Debug, Clone)]
pub struct StoreOptions {
    /// Reintentos por petición ante errores transitorios.
    pub max_retries: usize,
    /// Tiempo máximo acumulado de reintentos de una petición.
    pub retry_timeout: Duration,
    /// Tiempo máximo de una petición.
    pub request_timeout: Duration,
    /// Tiempo máximo para conectar.
    pub connect_timeout: Duration,
    /// Rangos de bytes separados por como máximo esta distancia se piden en
    /// una sola petición. Por defecto 1 MiB, como `object_store`.
    pub coalesce_gap: u64,
}

impl Default for StoreOptions {
    fn default() -> Self {
        Self {
            // 6 reintentos con espera desde 0,25 s, doblando hasta 5 s: unos
            // 13 s en total. Con 4 desde 0,1 s (1,5 s) se observaron cortes
            // de Wi-Fi de pocos segundos que hacían fallar trabajos enteros
            // (docs/STABILITY.md, Fase 5).
            max_retries: 6,
            retry_timeout: Duration::from_secs(60),
            request_timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            coalesce_gap: object_store::OBJECT_STORE_COALESCE_DEFAULT,
        }
    }
}

/// Recurso resuelto.
#[derive(Debug, Clone)]
pub struct Location {
    /// Texto original (para mensajes).
    pub url: String,
    /// Almacén.
    pub store: Arc<dyn ObjectStore>,
    /// Ruta dentro del almacén.
    pub path: Path,
    /// `true` si es remoto.
    pub remote: bool,
}

/// Resuelve una URL `http(s)://`, `file://` o una ruta local.
pub fn resolve(url: &str, opts: &StoreOptions) -> Result<Location> {
    let invalid =
        |d: String| FloRastError::InvalidInput(format!("ubicación no válida '{url}': {d}"));
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        crate::tls::ensure_provider()?;
        let parsed = url::Url::parse(url).map_err(|e| invalid(e.to_string()))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| invalid("falta el host".into()))?;
        let base = match parsed.port() {
            Some(p) => format!("{}://{host}:{p}", parsed.scheme()),
            None => format!("{}://{host}", parsed.scheme()),
        };
        let path = Path::from_url_path(parsed.path()).map_err(|e| invalid(e.to_string()))?;
        let retry = RetryConfig {
            backoff: BackoffConfig::default(),
            max_retries: opts.max_retries,
            retry_timeout: opts.retry_timeout,
        };
        // object_store rechaza http:// por defecto (`https_only`), con un error
        // opaco ("builder error"). Se permite solo si el usuario lo pidió.
        let client = ClientOptions::new()
            .with_timeout(opts.request_timeout)
            .with_connect_timeout(opts.connect_timeout)
            .with_allow_http(parsed.scheme() == "http");
        let store = HttpBuilder::new()
            .with_url(base)
            .with_retry(retry)
            .with_client_options(client)
            .build()
            .map_err(|e| invalid(e.to_string()))?;
        return Ok(Location {
            url: url.to_owned(),
            store: Arc::new(store),
            path,
            remote: true,
        });
    }
    let fs_path = if lower.starts_with("file://") {
        url::Url::parse(url)
            .map_err(|e| invalid(e.to_string()))?
            .to_file_path()
            .map_err(|()| invalid("URL file:// no convertible a ruta".into()))?
    } else if lower.contains("://") {
        return Err(FloRastError::Unsupported {
            what: format!("el esquema de '{url}'"),
            suggestion: "En esta versión se admiten http(s)://, file:// y rutas locales.".into(),
        });
    } else {
        std::path::PathBuf::from(url)
    };
    let abs = std::path::absolute(&fs_path).map_err(|e| FloRastError::io(&fs_path, e))?;
    if !abs.is_file() {
        return Err(FloRastError::NotFound {
            url: url.to_owned(),
        });
    }
    let path = Path::from_absolute_path(&abs).map_err(|e| invalid(e.to_string()))?;
    Ok(Location {
        url: url.to_owned(),
        store: Arc::new(LocalFileSystem::new()),
        path,
        remote: false,
    })
}

/// Traduce un error de `object_store` con contexto.
pub(crate) fn store_error(loc_url: &str, remote: bool, e: object_store::Error) -> FloRastError {
    match e {
        object_store::Error::NotFound { .. } => FloRastError::NotFound {
            url: loc_url.to_owned(),
        },
        object_store::Error::NotSupported { source } => FloRastError::Unsupported {
            what: format!("leer '{loc_url}' por partes ({source})"),
            suggestion: "El servidor no admite lecturas parciales (HTTP Range). Descargue el \
                         archivo o use un servidor que las admita (S3, GCS, Azure, nginx…)."
                .into(),
        },
        other if remote => FloRastError::Network {
            url: loc_url.to_owned(),
            message: format!(
                "la lectura falló después de los reintentos configurados; compruebe la \
                 conexión o aumente `max_retries`/`retry_timeout` (detalle: {other})"
            ),
            source: Some(Box::new(other)),
        },
        other => FloRastError::io(loc_url, std::io::Error::other(other.to_string())),
    }
}

/// Traduce un error de `async-tiff` con contexto.
pub(crate) fn tiff_error(
    loc_url: &str,
    remote: bool,
    e: async_tiff::error::AsyncTiffError,
) -> FloRastError {
    use async_tiff::error::AsyncTiffError as E;
    match e {
        E::ObjectStore(se) => store_error(loc_url, remote, se),
        E::EndOfFile(expected, got) => FloRastError::CorruptFile {
            url: loc_url.to_owned(),
            detail: format!("archivo truncado: se esperaban {expected} bytes y llegaron {got}"),
        },
        other => FloRastError::CorruptFile {
            url: loc_url.to_owned(),
            detail: other.to_string(),
        },
    }
}
