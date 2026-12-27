// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Lee una ventana de un GeoTIFF con FloRast y la escribe en crudo (bandas
//! seguidas, fila-mayor) para compararla con otra herramienta.
//!
//! Uso: `cargo run -p florast-io --example dump_window -- <url-o-ruta> <col> <fila> <ancho> <alto> <salida.bin>`

use florast_core::Window;
use florast_io::{CogSource, StoreOptions};

fn main() -> std::process::ExitCode {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [url, col, row, w, h, out] = a.as_slice() else {
        eprintln!("uso: dump_window <url-o-ruta> <col> <fila> <ancho> <alto> <salida.bin>");
        return std::process::ExitCode::FAILURE;
    };
    let num = |s: &str| s.parse::<usize>().unwrap_or(0);
    let win = Window::new(num(col), num(row), num(w), num(h));
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: {e}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let r = rt.block_on(async {
        let s = CogSource::open(url, &StoreOptions::default()).await?;
        let d = s.read_window(win).await?;
        let bytes: Vec<u8> = match &d {
            florast_core::BlockData::U8(v) => v.iter().copied().collect(),
            _ => return Err(florast_core::FloRastError::internal("solo u8")),
        };
        std::fs::write(out, &bytes)
            .map_err(|e| florast_core::FloRastError::internal(e.to_string()))?;
        println!("{:?} -> {} bytes", d.dim(), bytes.len());
        Ok::<_, florast_core::FloRastError>(())
    });
    match r {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
