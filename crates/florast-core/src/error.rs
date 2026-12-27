// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Modelo de errores de FloRast.
//!
//! Cada variante lleva el contexto necesario para que el usuario final sepa
//! qué falló (qué archivo, qué bloque) y qué puede hacer.

use std::path::PathBuf;

/// Error genérico encadenable.
pub type BoxError = Box<dyn std::error::Error + Send + Sync + 'static>;

/// Resultado de FloRast.
pub type Result<T> = std::result::Result<T, FloRastError>;

/// Error de FloRast.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum FloRastError {
    /// El usuario canceló la operación.
    #[error("operación cancelada")]
    Cancelled,

    /// Un parámetro no es válido.
    #[error("parámetro no válido: {0}")]
    InvalidInput(String),

    /// La operación o el formato no están soportados.
    #[error("no soportado: {what}. {suggestion}")]
    Unsupported {
        /// Qué no está soportado.
        what: String,
        /// Qué puede hacer el usuario.
        suggestion: String,
    },

    /// Fallo de red al acceder a un recurso remoto.
    #[error("error de red al leer '{url}': {message}")]
    Network {
        /// Recurso afectado.
        url: String,
        /// Descripción.
        message: String,
        /// Error de origen.
        #[source]
        source: Option<BoxError>,
    },

    /// El recurso no existe.
    #[error("no se encontró '{url}'")]
    NotFound {
        /// Recurso buscado.
        url: String,
    },

    /// Archivo corrupto, truncado o malformado.
    #[error("archivo corrupto o no válido '{url}': {detail}")]
    CorruptFile {
        /// Archivo afectado.
        url: String,
        /// Descripción.
        detail: String,
    },

    /// Error de entrada/salida local (permisos, disco lleno, etc.).
    #[error("error de archivo '{}': {source}", path.display())]
    Io {
        /// Ruta afectada.
        path: PathBuf,
        /// Error del sistema.
        #[source]
        source: std::io::Error,
    },

    /// No hay memoria suficiente.
    #[error("memoria insuficiente para {context}")]
    OutOfMemory {
        /// Bytes solicitados.
        needed: u64,
        /// Para qué.
        context: String,
    },

    /// Error interno (incluye panics capturados). Indica un defecto de FloRast.
    #[error("error interno de FloRast (por favor, repórtelo): {message}")]
    Internal {
        /// Descripción.
        message: String,
    },
}

impl FloRastError {
    /// `true` si el error se debe a una cancelación.
    pub fn is_cancelled(&self) -> bool {
        matches!(self, Self::Cancelled)
    }

    /// Construye un error interno.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::Internal {
            message: message.into(),
        }
    }

    /// Copia del error para entregarlo a varios consumidores (p. ej. todos los
    /// bloques que esperaban una tesela que no se pudo leer). Conserva la
    /// variante y el texto; las causas encadenadas se resumen en el mensaje.
    pub fn duplicate(&self) -> Self {
        match self {
            Self::Cancelled => Self::Cancelled,
            Self::InvalidInput(m) => Self::InvalidInput(m.clone()),
            Self::Unsupported { what, suggestion } => Self::Unsupported {
                what: what.clone(),
                suggestion: suggestion.clone(),
            },
            Self::Network {
                url,
                message,
                source,
            } => Self::Network {
                url: url.clone(),
                message: match source {
                    Some(s) if !message.contains(&s.to_string()) => format!("{message} ({s})"),
                    _ => message.clone(),
                },
                source: None,
            },
            Self::NotFound { url } => Self::NotFound { url: url.clone() },
            Self::CorruptFile { url, detail } => Self::CorruptFile {
                url: url.clone(),
                detail: detail.clone(),
            },
            Self::Io { path, source } => Self::Io {
                path: path.clone(),
                source: std::io::Error::new(source.kind(), source.to_string()),
            },
            Self::OutOfMemory { needed, context } => Self::OutOfMemory {
                needed: *needed,
                context: context.clone(),
            },
            Self::Internal { message } => Self::Internal {
                message: message.clone(),
            },
        }
    }

    /// Construye un error de E/S local.
    pub fn io(path: impl Into<PathBuf>, source: std::io::Error) -> Self {
        Self::Io {
            path: path.into(),
            source,
        }
    }
}
