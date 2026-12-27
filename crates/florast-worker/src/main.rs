// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! `florast-worker`: trabajador de FloRast en un proceso separado (modo
//! aislado, ver `docs/DESIGN.md` §5.6).
//!
//! Protocolo: JSON por líneas (UTF-8).
//!
//! - **stdin**, primera línea: el pedido,
//!   `{"op": "composite" | "zonal", "params": {...}, "engine": {"memory_mib": 512, "threads": 3}}`.
//!   Líneas siguientes: `{"op": "cancel"}`. **Cerrar stdin también cancela**: si
//!   el proceso padre (QGIS) muere, el trabajador no sigue trabajando solo.
//! - **stdout**, un mensaje por línea:
//!   - `{"type": "started", "pid": …, "version": …}`
//!   - `{"type": "progress", "stage": …, "fraction": …, "blocks_done": …, "blocks_total": …, "elapsed": …, "eta": …}` (≤ 10 por segundo)
//!   - `{"type": "log", "level": "warning", "message": …}`
//!   - al final, uno de `{"type": "result", "path": …, "blocks": …, "elapsed": …, "report": {…}}`
//!     o `{"type": "error", "kind": "Network" | "Cancelled" | …, "message": …}`.
//! - Código de salida: 0 éxito, 1 error, 2 cancelado, 3 pedido no válido.
//!
//! Para las pruebas de estabilidad existe `{"op": "_abort"}`, que termina el
//! proceso de golpe (como un fallo nativo) sin escribir nada.

use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use florast_core::{
    CancelToken, Engine, EngineOptions, FloRastError, MemoryLimit, PrepareFn, RunOptions,
};
use florast_io::{CogOptions, Compression};
use florast_stac::composite::{Composite, CompositeReport, SpectralIndex, Statistic};
use florast_vector::zonal::{Zonal, ZonalReport};
use serde_json::{Value, json};

/// Escribe un mensaje en stdout (una línea) y lo envía de inmediato. Si el
/// padre cerró el pipe, no hay a quién informar: se ignora.
fn emit(v: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{v}");
    let _ = out.flush();
}

fn kind(e: &FloRastError) -> &'static str {
    match e {
        FloRastError::Cancelled => "Cancelled",
        FloRastError::InvalidInput(_) => "InvalidInput",
        FloRastError::Unsupported { .. } => "Unsupported",
        FloRastError::Network { .. } => "Network",
        FloRastError::NotFound { .. } => "NotFound",
        FloRastError::CorruptFile { .. } => "CorruptFile",
        FloRastError::Io { .. } => "File",
        FloRastError::OutOfMemory { .. } => "OutOfMemory",
        _ => "Internal",
    }
}

fn bad(msg: impl Into<String>) -> FloRastError {
    FloRastError::InvalidInput(msg.into())
}

fn opt_f64(p: &Value, k: &str) -> Result<Option<f64>, FloRastError> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_f64()
            .map(Some)
            .ok_or_else(|| bad(format!("'{k}' debe ser un número"))),
    }
}

fn opt_str<'a>(p: &'a Value, k: &str) -> Result<Option<&'a str>, FloRastError> {
    match p.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| bad(format!("'{k}' debe ser texto"))),
    }
}

/// Arma el pedido de composición desde `params` (mismos nombres y valores
/// por defecto que `florast.composite` en Python).
fn composite_from(p: &Value) -> Result<Composite, FloRastError> {
    let aoi = opt_str(p, "aoi")?;
    let bbox: Option<[f64; 4]> = match p.get("bbox") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_array()
                .filter(|a| a.len() == 4)
                .and_then(|a| {
                    let v: Option<Vec<f64>> = a.iter().map(Value::as_f64).collect();
                    v.and_then(|v| v.try_into().ok())
                })
                .ok_or_else(|| bad("'bbox' debe ser [oeste, sur, este, norte]"))?,
        ),
    };
    let bbox = match (bbox, aoi) {
        (Some(b), None) => b,
        (None, Some(_)) => [0.0; 4],
        (Some(_), Some(_)) => return Err(bad("dé 'bbox' o 'aoi', no ambos")),
        (None, None) => return Err(bad("falta la región: 'bbox' o 'aoi'")),
    };
    let datetime = opt_str(p, "datetime")?.ok_or_else(|| bad("falta 'datetime'"))?;
    let output = opt_str(p, "output")?.ok_or_else(|| bad("falta 'output'"))?;
    let mut c = Composite::new(bbox, datetime, output);
    c.aoi = aoi.map(Into::into);
    if let Some(s) = opt_str(p, "index")? {
        c.index = SpectralIndex::parse(s)?;
    }
    if let Some(s) = opt_str(p, "statistic")? {
        c.statistic = Statistic::parse(s)?;
    }
    c.max_cloud = opt_f64(p, "max_cloud")?;
    if let Some(v) = p.get("scl_exclude").filter(|v| !v.is_null()) {
        c.scl_exclude = v
            .as_array()
            .and_then(|a| a.iter().map(Value::as_f64).collect())
            .ok_or_else(|| bad("'scl_exclude' debe ser una lista de números"))?;
    }
    if let Some(z) = opt_f64(p, "utm_zone")? {
        c.utm_zone = Some(z as u8);
    }
    if let Some(r) = opt_f64(p, "resolution")? {
        c.resolution = r;
    }
    if let Some(s) = opt_str(p, "catalog")? {
        c.catalog = s.into();
    }
    if let Some(s) = opt_str(p, "collection")? {
        c.collection = s.into();
    }
    c.skip_failed = p
        .get("skip_failed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let tile = opt_f64(p, "tile_size")?.map_or(512, |t| t as usize);
    let level = opt_f64(p, "deflate_level")?.map_or(6, |l| l as u32);
    c.cog = CogOptions {
        tile_size: tile,
        compression: if level == 0 {
            Compression::None
        } else {
            Compression::Deflate {
                level: level.min(9),
            }
        },
        ..CogOptions::default()
    };
    Ok(c)
}

/// Arma el pedido de estadísticas zonales (mismos nombres que
/// `florast.zonal_stats`).
fn zonal_from(p: &Value) -> Result<Zonal, FloRastError> {
    let raster = opt_str(p, "raster")?.ok_or_else(|| bad("falta 'raster'"))?;
    let zones = opt_str(p, "zones")?.ok_or_else(|| bad("falta 'zones'"))?;
    let output = opt_str(p, "output")?.ok_or_else(|| bad("falta 'output'"))?;
    let mut z = Zonal::new(raster, zones, output);
    if let Some(b) = opt_f64(p, "band")? {
        z.band = b as usize;
    }
    if let Some(b) = opt_f64(p, "block_size")? {
        z.block_size = b as usize;
    }
    Ok(z)
}

/// Informe del trabajo, según la operación.
enum Report {
    Composite(Arc<Mutex<CompositeReport>>),
    Zonal(Arc<Mutex<ZonalReport>>),
}

impl Report {
    fn warnings(&self) -> Vec<String> {
        match self {
            Self::Composite(r) => r.lock().map(|r| r.warnings.clone()).unwrap_or_default(),
            Self::Zonal(r) => r.lock().map(|r| r.warnings.clone()).unwrap_or_default(),
        }
    }

    fn json(&self) -> Value {
        match self {
            Self::Composite(r) => r.lock().map_or(Value::Null, |r| {
                let (bytes, requests) = r.io_totals();
                json!({
                    "items": r.items, "days": r.days, "epsg": r.epsg,
                    "width": r.size.0, "height": r.size.1,
                    "bytes_read": bytes, "requests": requests,
                    "warnings": r.warnings,
                })
            }),
            Self::Zonal(r) => r.lock().map_or(Value::Null, |r| {
                let (bytes, requests) = r.io_totals();
                json!({
                    "features": r.features, "features_inside": r.features_inside,
                    "width": r.raster_size.0, "height": r.raster_size.1,
                    "window": r.window.map(|w| [w.col, w.row, w.width, w.height]),
                    "vector_bytes": r.vector_bytes,
                    "bytes_read": bytes, "requests": requests,
                    "warnings": r.warnings,
                })
            }),
        }
    }
}

/// Trabajo a lanzar e informe, desde la operación y sus parámetros.
fn job_from(op: &str, params: &Value) -> Result<(PrepareFn, Report), FloRastError> {
    match op {
        "composite" => {
            let c = composite_from(params)?;
            let report = Arc::new(Mutex::new(CompositeReport::default()));
            let rep = Arc::clone(&report);
            Ok((
                Box::new(move |p| florast_stac::composite::prepare(&c, p, &rep)),
                Report::Composite(report),
            ))
        }
        "zonal" => {
            let z = zonal_from(params)?;
            let report = Arc::new(Mutex::new(ZonalReport::default()));
            let rep = Arc::clone(&report);
            Ok((
                Box::new(move |p| florast_vector::zonal::prepare(&z, p, &rep)),
                Report::Zonal(report),
            ))
        }
        _ => Err(bad(format!(
            "operación '{op}' desconocida (use 'composite' o 'zonal')"
        ))),
    }
}

fn main() -> ExitCode {
    match std::panic::catch_unwind(run) {
        Ok(code) => code,
        Err(p) => {
            emit(&json!({
                "type": "error", "kind": "Internal",
                "message": format!(
                    "error interno de FloRast (por favor, repórtelo): panic: {}",
                    florast_core::panic::panic_message(&*p)
                ),
            }));
            ExitCode::from(1)
        }
    }
}

fn run() -> ExitCode {
    let stdin = std::io::stdin();
    let mut first = String::new();
    if stdin.lock().read_line(&mut first).unwrap_or(0) == 0 {
        emit(
            &json!({"type": "error", "kind": "InvalidInput", "message": "no llegó ningún pedido por stdin"}),
        );
        return ExitCode::from(3);
    }
    let req: Value = match serde_json::from_str(first.trim()) {
        Ok(v) => v,
        Err(e) => {
            emit(
                &json!({"type": "error", "kind": "InvalidInput", "message": format!("pedido no válido (JSON): {e}")}),
            );
            return ExitCode::from(3);
        }
    };
    let op = req.get("op").and_then(Value::as_str).unwrap_or("");
    if op == "_abort" {
        std::process::abort();
    }
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    let (prepare, report) = match job_from(op, &params) {
        Ok(j) => j,
        Err(e) => {
            emit(&json!({"type": "error", "kind": kind(&e), "message": e.to_string()}));
            return ExitCode::from(3);
        }
    };
    let eng = req.get("engine").cloned().unwrap_or(Value::Null);
    let opts = EngineOptions {
        memory: match eng.get("memory_mib").and_then(Value::as_u64) {
            Some(m) => MemoryLimit::Bytes(m.saturating_mul(1024 * 1024)),
            None => MemoryLimit::Auto,
        },
        compute_threads: eng
            .get("threads")
            .and_then(Value::as_u64)
            .map(|t| t as usize),
        ..Default::default()
    };
    emit(
        &json!({"type": "started", "pid": std::process::id(), "version": env!("CARGO_PKG_VERSION")}),
    );
    let engine = match Engine::new(opts) {
        Ok(e) => e,
        Err(e) => {
            emit(&json!({"type": "error", "kind": kind(&e), "message": e.to_string()}));
            return ExitCode::from(1);
        }
    };

    // Lector de stdin: `cancel` o fin de stdin (padre muerto) cancelan.
    let cancel = CancelToken::new();
    let c2 = cancel.clone();
    let _ = std::thread::Builder::new()
        .name("florast-stdin".into())
        .spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                let op = serde_json::from_str::<Value>(line.trim())
                    .ok()
                    .and_then(|v| v.get("op").and_then(Value::as_str).map(str::to_owned));
                if op.as_deref() == Some("cancel") {
                    break;
                }
            }
            c2.cancel();
        });

    let run = RunOptions {
        cancel,
        ..RunOptions::default()
    };
    let job = match engine.spawn_prepared(prepare, run) {
        Ok(j) => j,
        Err(e) => {
            emit(&json!({"type": "error", "kind": kind(&e), "message": e.to_string()}));
            return ExitCode::from(1);
        }
    };
    let mut last: Option<(String, usize)> = None;
    let mut sent_warnings = 0usize;
    let result = loop {
        let done = job.wait_timeout(Duration::from_millis(100));
        let p = job.progress();
        let key = (p.stage.clone(), p.blocks_done);
        if last.as_ref() != Some(&key) {
            emit(&json!({
                "type": "progress", "stage": p.stage, "fraction": p.fraction,
                "blocks_done": p.blocks_done, "blocks_total": p.blocks_total,
                "elapsed": p.elapsed.as_secs_f64(), "eta": p.eta.map(|e| e.as_secs_f64()),
            }));
            last = Some(key);
        }
        let warnings = report.warnings();
        for w in warnings.iter().skip(sent_warnings) {
            emit(&json!({"type": "log", "level": "warning", "message": w}));
        }
        sent_warnings = warnings.len();
        if let Some(r) = done {
            break r;
        }
    };
    let rep = report.json();
    match result {
        Ok(o) => {
            emit(&json!({
                "type": "result", "path": o.path.to_string_lossy(), "blocks": o.blocks,
                "elapsed": o.elapsed.as_secs_f64(),
                "memory_limit": engine.memory_budget().limit(),
                "memory_peak": engine.memory_budget().peak(),
                "report": rep,
            }));
            ExitCode::SUCCESS
        }
        Err(e) => {
            emit(&json!({"type": "error", "kind": kind(&e), "message": e.to_string()}));
            ExitCode::from(if e.is_cancelled() { 2 } else { 1 })
        }
    }
}
