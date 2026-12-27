// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Random Forest contra scikit-learn (`tools/ml-ref/make_sklearn_ref.py`).
//! Usa la carpeta `FLORAST_SK_REF`; sin la variable no hace nada.
#![cfg(feature = "classic")]
#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::Arc;

use florast_core::{CancelToken, ComputePool, MemoryBudget};
use florast_ml::{Forest, ForestOptions, ModelInfo, SampleSet, Svm, SvmOptions, load_forest};
use ndarray::Array2;

fn dir() -> Option<PathBuf> {
    let d = std::env::var("FLORAST_SK_REF").ok().map(PathBuf::from);
    if d.is_none() {
        eprintln!("FLORAST_SK_REF no definida: se omite");
    }
    d
}

/// Imprime y, en GitHub Actions, deja el texto como anotación pública.
fn report(msg: &str) {
    println!("{msg}");
    if std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
        println!("::notice title=florast-ml::{msg}");
    }
}

fn table(path: PathBuf, columns: usize) -> Array2<f32> {
    let b = std::fs::read(path).unwrap();
    let v: Vec<f32> = b
        .as_chunks()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    Array2::from_shape_vec((v.len() / columns, columns), v).unwrap()
}

#[test]
fn exported_forest_predicts_the_same() {
    let Some(d) = dir() else { return };
    let path = d.join("forest.safetensors");
    let info = ModelInfo::read(&path).unwrap();
    let f = load_forest(&info, &path).unwrap();
    let k = info.classes.len();
    let x = table(d.join("xt.bin"), info.in_channels);
    let b = std::fs::read(d.join("forest_proba.bin")).unwrap();
    let want: Vec<f64> = b
        .as_chunks()
        .0
        .iter()
        .map(|c| f64::from_le_bytes(*c))
        .collect();
    assert_eq!(want.len(), x.nrows() * k);
    let mut p = vec![0.0; k];
    let (mut worst, mut other) = (0.0f64, 0);
    for (r, want) in x.outer_iter().zip(want.chunks(k)) {
        f.predict(r, &mut p);
        for (a, b) in p.iter().zip(want) {
            worst = worst.max((a - b).abs());
        }
        let top = |v: &[f64]| (0..k).fold(0, |m, i| if v[i] > v[m] { i } else { m });
        other += usize::from(top(&p) != top(want));
    }
    report(&format!(
        "bosque de scikit-learn en FloRast: diferencia máxima {worst:.1e}, {other} de {} píxeles \
         con otra clase",
        x.nrows()
    ));
    assert!(worst < 1e-6);
    // Solo podría cambiar un empate exacto, por el redondeo a f32 de las hojas.
    assert!(other * 1000 <= x.nrows());
}

#[test]
fn training_is_as_good() {
    let Some(d) = dir() else { return };
    let info: serde_json::Value =
        serde_json::from_slice(&std::fs::read(d.join("sklearn.json")).unwrap()).unwrap();
    let (p, k) = (
        info["features"].as_u64().unwrap() as usize,
        info["classes"].as_u64().unwrap() as usize,
    );
    let budget = MemoryBudget::new(512 << 20);
    let sample = Arc::new(SampleSet::from_parts(
        table(d.join("x.bin"), p),
        std::fs::read(d.join("y.bin")).unwrap(),
        budget.try_reserve(0).unwrap(),
    ));
    let (xt, yt) = (
        table(d.join("xt.bin"), p),
        std::fs::read(d.join("yt.bin")).unwrap(),
    );
    let ours: Vec<f64> = (0..5)
        .map(|seed| {
            let o = ForestOptions {
                trees: 100,
                max_depth: None,
                min_leaf: 1,
                class_weights: None,
                seed,
            };
            let (f, _) = futures::executor::block_on(Forest::train(
                &sample,
                k,
                &o,
                &ComputePool::inline(),
                1,
                &budget,
                &CancelToken::new(),
                &|_, _| {},
            ))
            .unwrap();
            let start = std::time::Instant::now();
            let got = f.classify(&xt);
            if seed == 0 {
                // Con --release, sirve para estimar cuánto tarda un ortomosaico.
                report(&format!(
                    "aplicar 100 árboles ({} nodos): {:.2} µs por píxel en un hilo",
                    f.nodes(),
                    start.elapsed().as_secs_f64() * 1e6 / got.len() as f64
                ));
            }
            let hit = got.iter().zip(&yt).filter(|(a, b)| a == b).count();
            hit as f64 / yt.len() as f64
        })
        .collect();
    let theirs: Vec<f64> = info["accuracy"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len() as f64;
    report(&format!(
        "entrenar un bosque: exactitud media FloRast {:.4}, scikit-learn {:.4} (5 semillas)",
        mean(&ours),
        mean(&theirs)
    ));
    assert!(
        (mean(&ours) - mean(&theirs)).abs() < 0.01,
        "{ours:?} {theirs:?}"
    );
}

#[test]
fn svm_reaches_the_same_solution() {
    let Some(d) = dir() else { return };
    let info: serde_json::Value =
        serde_json::from_slice(&std::fs::read(d.join("sklearn.json")).unwrap()).unwrap();
    let number = |k: &str| info[k].as_u64().unwrap() as usize;
    let (p, k, n) = (number("features"), number("classes"), number("svm_samples"));
    let budget = MemoryBudget::new(512 << 20);
    let x = table(d.join("x.bin"), p);
    let xt = table(d.join("xt.bin"), p);
    for (rbf, name, y) in [(true, "rbf", "y.bin"), (false, "linear", "yl.bin")] {
        let sample = SampleSet::from_parts(
            Array2::from_shape_fn((n, p), |i| x[i]),
            std::fs::read(d.join(y)).unwrap()[..n].to_vec(),
            budget.try_reserve(0).unwrap(),
        );
        let o = SvmOptions {
            rbf,
            c: 2.0,
            gamma: None,
            tolerance: 1e-4,
            class_weights: None,
        };
        let (m, slow) = futures::executor::block_on(Svm::train(
            &sample,
            k,
            &o,
            &ComputePool::inline(),
            1,
            &budget,
            &CancelToken::new(),
            &|_, _| {},
        ))
        .unwrap();
        assert!(slow.is_empty(), "{name}: {slow:?}");
        let b = std::fs::read(d.join(format!("svm_{name}.bin"))).unwrap();
        let want: Vec<f64> = b
            .as_chunks()
            .0
            .iter()
            .map(|c| f64::from_le_bytes(*c))
            .collect();
        assert_eq!(want.len(), xt.nrows() * k);
        let (mut worst, mut other) = (0.0f64, 0);
        let mut got = vec![0.0; k];
        let start = std::time::Instant::now();
        for (r, want) in xt.outer_iter().zip(want.chunks(k)) {
            m.predict(r, &mut got);
            for (a, b) in got.iter().zip(want) {
                worst = worst.max((a - b).abs());
            }
            let top = |v: &[f64]| (0..k).fold(0, |m, i| if v[i] > v[m] { i } else { m });
            other += usize::from(top(&got) != top(want));
        }
        report(&format!(
            "SVM {name} contra scikit-learn: diferencia máxima {worst:.1e}, {other} de {} píxeles \
             con otra clase; {} vectores, {:.2} µs por píxel en un hilo",
            xt.nrows(),
            m.support(),
            start.elapsed().as_secs_f64() * 1e6 / xt.nrows() as f64
        ));
        assert!(worst < 2e-3, "{name}: {worst}");
        assert!(other * 500 <= xt.nrows(), "{name}: {other}");
    }
}
