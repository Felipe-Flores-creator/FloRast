// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Instalación del proveedor criptográfico de rustls.
//!
//! `reqwest` se compila con `rustls-no-provider` para no arrastrar
//! `aws-lc-sys` (C). El proveedor se instala una sola vez por proceso.

use std::sync::OnceLock;

use florast_core::{FloRastError, Result};

static INIT: OnceLock<std::result::Result<(), String>> = OnceLock::new();

/// Garantiza que haya un proveedor TLS instalado. Idempotente.
pub fn ensure_provider() -> Result<()> {
    INIT.get_or_init(install)
        .clone()
        .map_err(|e| FloRastError::Unsupported {
            what: "conexiones HTTPS en este equipo".into(),
            suggestion: e,
        })
}

#[cfg(feature = "tls-graviola")]
fn install() -> std::result::Result<(), String> {
    let missing = missing_cpu_features();
    if !missing.is_empty() {
        return Err(format!(
            "el procesador no tiene las instrucciones {missing:?} que exige el backend TLS \
             'graviola'; use una compilación de FloRast con otro backend TLS"
        ));
    }
    // Si otra librería del proceso ya instaló un proveedor, se respeta.
    let _ = rustls::crypto::CryptoProvider::install_default(rustls_graviola::default_provider());
    Ok(())
}

#[cfg(not(feature = "tls-graviola"))]
fn install() -> std::result::Result<(), String> {
    if rustls::crypto::CryptoProvider::get_default().is_some() {
        Ok(())
    } else {
        Err("FloRast se compiló sin backend TLS y no hay ningún proveedor instalado".into())
    }
}

/// Instrucciones de CPU que `graviola` 0.4 declara obligatorias.
#[cfg(feature = "tls-graviola")]
fn missing_cpu_features() -> Vec<&'static str> {
    #[allow(unused_mut)]
    let mut missing = Vec::new();
    #[cfg(target_arch = "x86_64")]
    {
        let checks = [
            ("aes", std::arch::is_x86_feature_detected!("aes")),
            ("ssse3", std::arch::is_x86_feature_detected!("ssse3")),
            ("avx", std::arch::is_x86_feature_detected!("avx")),
            ("avx2", std::arch::is_x86_feature_detected!("avx2")),
            ("adx", std::arch::is_x86_feature_detected!("adx")),
            ("bmi2", std::arch::is_x86_feature_detected!("bmi2")),
            (
                "pclmulqdq",
                std::arch::is_x86_feature_detected!("pclmulqdq"),
            ),
        ];
        missing.extend(checks.iter().filter(|(_, ok)| !ok).map(|(n, _)| *n));
    }
    #[cfg(target_arch = "aarch64")]
    {
        let checks = [
            ("aes", std::arch::is_aarch64_feature_detected!("aes")),
            ("sha2", std::arch::is_aarch64_feature_detected!("sha2")),
            ("pmull", std::arch::is_aarch64_feature_detected!("pmull")),
            ("neon", std::arch::is_aarch64_feature_detected!("neon")),
        ];
        missing.extend(checks.iter().filter(|(_, ok)| !ok).map(|(n, _)| *n));
    }
    missing
}
