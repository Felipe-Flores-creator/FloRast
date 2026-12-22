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

#[test]
fn resunet_matches_pytorch() {
    let Ok(dir) = std::env::var("FLORAST_ML_REF") else {
        eprintln!("FLORAST_ML_REF no definida: se omite la comparación con PyTorch");
        return;
    };
    let dir = Path::new(&dir);
    let path = dir.join("resunet.safetensors");
    let info = ModelInfo::read(&path).unwrap();
    // Se carga como lo hace `segment` en producción: según los metadatos.
    let m = florast_ml::load_model(&info, &path).unwrap();
    let x = Array3::from_shape_vec((3, 64, 96), read_f32(&dir.join("input.bin"))).unwrap();
    let want =
        Array3::from_shape_vec((2, 64, 96), read_f32(&dir.join("expected_resunet.bin"))).unwrap();
    let got = m.predict(x.view()).unwrap();
    let max = got
        .iter()
        .zip(want.iter())
        .map(|(a, b)| (a - b).abs())
        .fold(0f32, f32::max);
    let flips = (0..64 * 96)
        .filter(|i| {
            let (r, c) = (i / 96, i % 96);
            (got[[1, r, c]] > got[[0, r, c]]) != (want[[1, r, c]] > want[[0, r, c]])
        })
        .count();
    report(&format!(
        "U-Net ResNet-18 FloRast vs PyTorch/torchvision: diferencia máx {max:.3e}, \
         píxeles con otra clase {flips} de 6144"
    ));
    assert!(max < 1e-3, "diferencia máxima {max}");
}

#[test]
fn retinanet_matches_torchvision() {
    use florast_ml::detect::{anchor_sizes, base_anchors, grid_anchors};
    use florast_ml::{DetectOptions, RetinaNetModel};
    let Ok(dir) = std::env::var("FLORAST_ML_REF") else {
        eprintln!("FLORAST_ML_REF no definida: se omite la comparación con torchvision");
        return;
    };
    let dir = Path::new(&dir);
    let sh: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("det_shapes.json")).unwrap())
            .unwrap();
    let u = |v: &serde_json::Value| v.as_u64().unwrap() as usize;
    let (h, w) = (u(&sh["input"][1]), u(&sh["input"][2]));
    let m = RetinaNetModel::load_safetensors(1, dir.join("retinanet.safetensors")).unwrap();
    let img = Array3::from_shape_vec((3, h, w), read_f32(&dir.join("det_input.bin"))).unwrap();
    let opts = DetectOptions::default();
    let (p, (oh, ow)) = RetinaNetModel::preprocess(img.view(), &opts).unwrap();
    let (_, ph, pw) = p.dim();
    assert_eq!([oh, ow], [u(&sh["resized"][0]), u(&sh["resized"][1])]);
    assert_eq!([ph, pw], [u(&sh["padded"][0]), u(&sh["padded"][1])]);
    let x = burn::tensor::Tensor::<4>::from_data(
        burn::tensor::TensorData::new(p.into_raw_vec_and_offset().0, [1, 3, ph, pw]),
        &burn::tensor::Device::flex(),
    );
    let levels = m.levels(x).unwrap();
    let logits: Vec<f32> = levels.iter().flat_map(|l| l.logits.clone()).collect();
    let reg: Vec<f32> = levels.iter().flat_map(|l| l.regression.clone()).collect();
    let diff = |a: &[f32], b: &[f32]| {
        assert_eq!(a.len(), b.len());
        a.iter().zip(b).map(|(x, y)| (x - y).abs()).fold(0f32, f32::max)
    };
    let dl = diff(&logits, &read_f32(&dir.join("det_logits.bin")));
    let dr = diff(&reg, &read_f32(&dir.join("det_regression.bin")));
    let mut anchors = Vec::new();
    for (l, sz) in levels.iter().zip(anchor_sizes()) {
        let g = grid_anchors(&base_anchors(&sz), l.h, l.w, ph / l.h, pw / l.w);
        anchors.extend(g.into_iter().flatten());
    }
    let da = diff(&anchors, &read_f32(&dir.join("det_anchors.bin")));
    report(&format!(
        "RetinaNet FloRast vs torchvision ({h}×{w} → {oh}×{ow}): logits máx {dl:.3e}, \
         regresión máx {dr:.3e}, anclas máx {da:.3e}"
    ));
    assert!(da == 0.0, "anclas distintas: {da}");
    assert!(dl < 1e-2 && dr < 1e-2, "logits {dl}, regresión {dr}");
}
