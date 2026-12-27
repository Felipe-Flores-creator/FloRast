// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Reintentos de la búsqueda STAC ante fallos transitorios, contra un
//! servidor HTTP local que responde una secuencia fija de estados.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use florast_core::FloRastError;
use florast_stac::{Client, Search};

const PAGE: &str = r#"{"type":"FeatureCollection","features":[{"type":"Feature","id":"a",
"bbox":[-72,-35,-71,-34],"properties":{"datetime":"2026-01-01T14:50:00Z"},"assets":{}}],"links":[]}"#;

/// Sirve, en orden, una respuesta por cada estado de `statuses` (200 lleva
/// `PAGE`); después de agotarlos, responde 200. Devuelve la URL raíz y el
/// contador de pedidos.
fn serve(statuses: Vec<u16>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let c2 = Arc::clone(&count);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { return };
            let mut r = BufReader::new(s.try_clone().unwrap());
            let mut len = 0usize;
            loop {
                let mut line = String::new();
                if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap_or(0);
                }
            }
            let mut body = vec![0; len];
            let _ = r.read_exact(&mut body);
            let i = c2.fetch_add(1, Ordering::SeqCst);
            let status = statuses.get(i).copied().unwrap_or(200);
            let payload = if status == 200 { PAGE } else { "fallo" };
            let _ = write!(
                s,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
        }
    });
    (url, count)
}

fn search(url: &str) -> Result<usize, FloRastError> {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let client = Client::new(url).unwrap();
    let s = Search::new("c", [-72.0, -35.0, -71.0, -34.0], "2026-01-01/2026-01-02");
    rt.block_on(client.search(&s)).map(|v| v.len())
}

#[test]
fn transient_errors_are_retried_with_backoff() {
    let (url, count) = serve(vec![503, 429]);
    let t = Instant::now();
    assert_eq!(search(&url).unwrap(), 1);
    assert_eq!(count.load(Ordering::SeqCst), 3);
    // Esperas de 0,5 s y 1 s.
    assert!(
        t.elapsed() >= Duration::from_millis(1400),
        "{:?}",
        t.elapsed()
    );
}

#[test]
fn persistent_server_errors_give_up_with_a_clear_error() {
    let (url, count) = serve(vec![502; 10]);
    let e = search(&url).unwrap_err();
    assert_eq!(count.load(Ordering::SeqCst), 4);
    let msg = e.to_string();
    assert!(matches!(e, FloRastError::Network { .. }), "{msg}");
    assert!(msg.contains("502") && msg.contains("4 intentos"), "{msg}");
}

#[test]
fn client_errors_are_not_retried() {
    let (url, count) = serve(vec![400]);
    let e = search(&url).unwrap_err();
    assert_eq!(count.load(Ordering::SeqCst), 1);
    assert!(e.to_string().contains("400"), "{e}");
}
