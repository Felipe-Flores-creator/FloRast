// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Muestra la especificación de un COG (local o remoto) y lee su primera tesela.
//!
//! Uso: `cargo run -p florast-io --example cog_info -- <url-o-ruta>`

use florast_core::{BlockSource, Window};
use florast_io::{CogSource, StoreOptions};

fn main() -> std::process::ExitCode {
    let Some(url) = std::env::args().nth(1) else {
        eprintln!("uso: cog_info <url-o-ruta>");
        return std::process::ExitCode::FAILURE;
    };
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
        let s = CogSource::open(&url, &StoreOptions::default()).await?;
        println!("IFDs: {}  teselas: {:?}", s.ifd_count(), s.tile_size());
        println!("{:#?}", s.spec());
        let (tw, th) = s.tile_size();
        let w = Window::new(0, 0, tw.min(s.spec().width), th.min(s.spec().height));
        let d = s.read_window(w).await?;
        println!("primera tesela: {:?} {:?}", d.dtype(), d.dim());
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
