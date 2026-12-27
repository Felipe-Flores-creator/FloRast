// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Servidor HTTP/1.1 mínimo para inyectar fallos de red: sirve un archivo con
//! lecturas parciales (`Range`) y puede cortar o colgar las respuestas de los
//! rangos que empiezan después de `fault_from` (la zona de teselas).

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Respuestas correctas.
    None,
    /// Declara el largo completo, envía la mitad y cierra la conexión.
    Truncate,
    /// Envía la mitad y se queda colgado (sin cerrar).
    Stall,
}

pub struct Server {
    pub url: String,
    pub requests: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub fn serve(data: Vec<u8>, name: &str, fault: Fault, fault_from: u64) -> Server {
    serve_inner(data, name, fault, fault_from, usize::MAX)
}

/// Como `serve` con `Fault::Truncate`, pero solo las primeras `failures`
/// respuestas de teselas fallan (corte transitorio).
pub fn serve_flaky(data: Vec<u8>, name: &str, fault_from: u64, failures: usize) -> Server {
    serve_inner(data, name, Fault::Truncate, fault_from, failures)
}

fn serve_inner(
    data: Vec<u8>,
    name: &str,
    fault: Fault,
    fault_from: u64,
    failures: usize,
) -> Server {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let data = Arc::new(data);
    let requests = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let left = Arc::new(AtomicUsize::new(failures));
    let (req2, stop2) = (Arc::clone(&requests), Arc::clone(&stop));
    std::thread::spawn(move || {
        while !stop2.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((s, _)) => {
                    let (d, r, st) = (Arc::clone(&data), Arc::clone(&req2), Arc::clone(&stop2));
                    let l = Arc::clone(&left);
                    std::thread::spawn(move || handle(s, &d, fault, fault_from, &r, &st, &l));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    });
    Server {
        url: format!("http://{addr}/{name}"),
        requests,
        stop,
    }
}

fn handle(
    mut s: TcpStream,
    data: &[u8],
    fault: Fault,
    fault_from: u64,
    requests: &AtomicUsize,
    stop: &AtomicBool,
    left: &AtomicUsize,
) {
    let _ = s.set_nonblocking(false);
    let mut reader = BufReader::new(match s.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    });
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let head = line.starts_with("HEAD");
        let mut range: Option<(u64, u64)> = None;
        loop {
            let mut h = String::new();
            if reader.read_line(&mut h).unwrap_or(0) == 0 {
                return;
            }
            if h == "\r\n" {
                break;
            }
            let lower = h.to_ascii_lowercase();
            if let Some(v) = lower.strip_prefix("range: bytes=") {
                let mut it = v.trim().split('-');
                let a = it.next().and_then(|x| x.parse().ok()).unwrap_or(0);
                let b = it
                    .next()
                    .and_then(|x| x.parse().ok())
                    .unwrap_or(data.len() as u64 - 1);
                range = Some((a, b.min(data.len() as u64 - 1)));
            }
        }
        requests.fetch_add(1, Ordering::Relaxed);
        let total = data.len() as u64;
        let (status, a, b) = match range {
            Some((a, b)) => ("206 Partial Content", a, b),
            None => ("200 OK", 0, total - 1),
        };
        let body = &data[a as usize..=b as usize];
        let mut hdr = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nContent-Type: image/tiff\r\n",
            body.len()
        );
        if range.is_some() {
            hdr.push_str(&format!("Content-Range: bytes {a}-{b}/{total}\r\n"));
        }
        hdr.push_str("\r\n");
        if s.write_all(hdr.as_bytes()).is_err() {
            return;
        }
        if head {
            continue;
        }
        let faulty = fault != Fault::None
            && range.is_some()
            && a >= fault_from
            && left
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
                .is_ok();
        if !faulty {
            if s.write_all(body).is_err() {
                return;
            }
            continue;
        }
        let _ = s.write_all(&body[..body.len() / 2]);
        let _ = s.flush();
        match fault {
            Fault::Stall => {
                while !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(20));
                }
                return;
            }
            _ => {
                let _ = s.shutdown(std::net::Shutdown::Both);
                return;
            }
        }
    }
}
