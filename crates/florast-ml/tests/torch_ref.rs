//! Compara la U-Net de FloRast (burn, Flex) con la misma red en PyTorch.
//!
//! La referencia la genera `tools/ml-ref/make_ref.py` en CI; la carpeta se
//! pasa en `FLORAST_ML_REF`. Sin esa variable la prueba no hace nada (en el
//! PC del usuario no se instala PyTorch).
#![cfg(feature = "nn")]
#![allow(clippy::unwrap_used)]

/// Imprime y, en GitHub Actions, deja el texto como anotación pública.
fn report(msg: &str) {
    println!("{msg}");
    if std::env::var("GITHUB_ACTIONS").as_deref() == Ok("true") {
        println!("::notice title=florast-ml::{}", msg.replace('\n', " "));
    }
}

use std::path::Path;

use florast_ml::{ModelInfo, Segmenter, UNetConfig, UNetModel};
use ndarray::Array3;

fn read_f32(p: &Path) -> Vec<f32> {
    std::fs::read(p)
        .unwrap()
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

#[test]
fn unet_matches_pytorch() {
    let Ok(dir) = std::env::var("FLORAST_ML_REF") else {
        eprintln!("FLORAST_ML_REF no definida: se omite la comparación con PyTorch");
        return;
    };
    let dir = Path::new(&dir);
    let shapes: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("shapes.json")).unwrap()).unwrap();
    let dims = |k: &str| -> Vec<usize> {
        shapes[k]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_u64().unwrap() as usize)
            .collect()
    };
    let (si, se) = (dims("input"), dims("expected"));
    let info = ModelInfo::read(dir.join("unet.safetensors")).unwrap();
    let cfg = UNetConfig {
        in_channels: info.in_channels,
        classes: info.classes.len(),
        base: info.base,
        depth: info.depth,
    };
    let m = UNetModel::load_safetensors(cfg, dir.join("unet.safetensors")).unwrap();
    let x =
        Array3::from_shape_vec((si[1], si[2], si[3]), read_f32(&dir.join("input.bin"))).unwrap();
    let want =
        Array3::from_shape_vec((se[1], se[2], se[3]), read_f32(&dir.join("expected.bin"))).unwrap();
    let got = m.predict(x.view()).unwrap();
    let max = got
        .iter()
        .zip(want.iter())
        .map(|(a, b)| (a - b).abs())
        .fold(0f32, f32::max);
    let mean = got
        .iter()
        .zip(want.iter())
        .map(|(a, b)| f64::from((a - b).abs()))
        .sum::<f64>()
        / got.len() as f64;
    let argmax_diff = (0..se[2] * se[3])
        .filter(|i| {
            let (r, c) = (i / se[3], i % se[3]);
            let am = |a: &Array3<f32>| {
                (0..se[1])
                    .max_by(|&p, &q| a[[p, r, c]].total_cmp(&a[[q, r, c]]))
                    .unwrap()
            };
            am(&got) != am(&want)
        })
        .count();
    report(&format!(
        "FloRast vs PyTorch: diferencia máx {max:.3e}, media {mean:.3e}, \
         píxeles con otra clase {argmax_diff} de {}",
        se[2] * se[3]
    ));
    assert!(max < 1e-4, "diferencia máxima {max}");
}
