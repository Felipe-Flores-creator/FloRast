// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! ¿Vale la pena un pool de buffers? Mide el costo de reservar y llenar un
//! buffer nuevo frente a reutilizar uno, para los tamaños de bloque del motor,
//! en 1 y N hilos a la vez.
//!
//! `allocbench <lado> <iteraciones> <hilos>`

use std::hint::black_box;
use std::time::Instant;

fn main() {
    let a: Vec<usize> = std::env::args()
        .skip(1)
        .filter_map(|s| s.parse().ok())
        .collect();
    let (side, iters, threads) = match a.as_slice() {
        [s, i, t] => (*s, *i, *t),
        _ => (512, 2000, 1),
    };
    let n = side * side;
    let run = |fresh: bool| {
        let t0 = Instant::now();
        std::thread::scope(|sc| {
            for _ in 0..threads {
                sc.spawn(|| {
                    let mut keep = vec![0f64; n];
                    for i in 0..iters {
                        if fresh {
                            let mut v = vec![0f64; n];
                            v[i % n] = 1.0;
                            for x in v.iter_mut() {
                                *x += 1.0;
                            }
                            black_box(&v);
                        } else {
                            keep.fill(0.0);
                            keep[i % n] = 1.0;
                            for x in keep.iter_mut() {
                                *x += 1.0;
                            }
                            black_box(&keep);
                        }
                    }
                });
            }
        });
        t0.elapsed().as_secs_f64() / (iters * threads) as f64 * 1e6
    };
    let reuse = run(false);
    let fresh = run(true);
    println!(
        "lado={side} ({:.1} MiB f64) hilos={threads}: nuevo {fresh:.1} µs, reutilizado {reuse:.1} µs, diferencia {:.1} µs por buffer",
        (n * 8) as f64 / 1048576.0,
        fresh - reuse
    );
}
