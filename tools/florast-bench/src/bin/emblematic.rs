// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Caso emblemático de la Fase 4: mediana de NDVI enmascarado con SCL sobre
//! Sentinel-2 L2A de Earth Search, en una grilla UTM a 10 m que puede cruzar
//! zonas UTM, bajo un presupuesto de memoria.
//!
//! `emblematic <salida.tif> <presupuesto_MiB> <oeste> <sur> <este> <norte> [--datetime I] [--zone Z] [--max-cloud P] [--threads N] [--tile N] [--cache F] [--order rows|strips]`
//!
//! El flujo está en `florast_stac::composite` (el mismo que usan los bindings
//! de Python): búsqueda STAC → ítems agrupados por día solar → por día y banda, un
//! mosaico de las escenas reproyectadas a la grilla (rojo y NIR bilineal, SCL
//! vecino más cercano; gana la escena adquirida primero, como en odc-stac) → una pila por banda (los días se leen uno a uno por
//! bloque) → grafo: NDVI enmascarado por día y mediana → COG Float32.
//!
//! Escribe también `<salida>.items.json` (días y URL usados) para que
//! `tests/reference/compare_emblematic.py` arme la referencia con las mismas
//! escenas.

use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use florast_bench::alloc::CountingAlloc;
use florast_core::{Engine, EngineOptions, MemoryLimit, RunOptions};
use florast_io::CogOptions;
use florast_stac::composite::{self, Composite, CompositeReport};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc::new();

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

struct Args {
    out: String,
    budget_mib: u64,
    bbox: [f64; 4],
    datetime: String,
    zone: u8,
    max_cloud: Option<f64>,
    threads: Option<usize>,
    tile: usize,
    cache: f64,
    rows: bool,
}

fn args() -> Res<Args> {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [out, budget, w, s, e, n, rest @ ..] = a.as_slice() else {
        return Err("uso: emblematic <salida.tif> <presupuesto_MiB> <oeste> <sur> <este> <norte> [--datetime I] [--zone Z] [--max-cloud P] [--threads N] [--tile N]".into());
    };
    let mut r = Args {
        out: out.clone(),
        budget_mib: budget.parse()?,
        bbox: [w.parse()?, s.parse()?, e.parse()?, n.parse()?],
        datetime: "2025-12-01T00:00:00Z/2026-02-28T23:59:59Z".into(),
        zone: 19,
        max_cloud: None,
        threads: None,
        tile: 512,
        cache: 0.25,
        rows: false,
    };
    let mut it = rest.iter();
    while let Some(k) = it.next() {
        let v = it.next().ok_or(format!("falta el valor de {k}"))?;
        match k.as_str() {
            "--datetime" => r.datetime = v.clone(),
            "--zone" => r.zone = v.parse()?,
            "--max-cloud" => r.max_cloud = Some(v.parse()?),
            "--threads" => r.threads = Some(v.parse()?),
            "--tile" => r.tile = v.parse()?,
            "--cache" => r.cache = v.parse()?,
            "--order" => r.rows = v == "rows",
            o => return Err(format!("opción desconocida: {o}").into()),
        }
    }
    Ok(r)
}

fn run() -> Res<()> {
    let a = args()?;
    let t0 = Instant::now();
    let engine = Engine::new(EngineOptions {
        memory: MemoryLimit::Bytes(a.budget_mib * 1024 * 1024),
        compute_threads: a.threads,
        cache_fraction: a.cache,
        strip_order: !a.rows,
        ..Default::default()
    })?;
    let mut req = Composite::new(a.bbox, &a.datetime, &a.out);
    req.max_cloud = a.max_cloud;
    req.utm_zone = Some(a.zone);
    req.cog = CogOptions {
        tile_size: a.tile,
        ..CogOptions::default()
    };
    let report = Arc::new(Mutex::new(CompositeReport::default()));
    let rep = Arc::clone(&report);
    let job = engine.spawn_prepared(
        Box::new(move |p| composite::prepare(&req, p, &rep)),
        RunOptions::default(),
    )?;
    // El pico del heap se mide desde que empieza el cálculo de bloques.
    let mut stage = String::new();
    let r = loop {
        if let Some(r) = job.wait_timeout(Duration::from_millis(50)) {
            break r?;
        }
        let p = job.progress();
        if p.stage != stage {
            println!("[{:>7.2?}] {}", t0.elapsed(), p.stage);
            if p.stage == "procesando bloques" {
                ALLOC.reset_peak();
            }
            stage = p.stage;
        }
    };
    let rep = report.lock().map_err(|_| "informe envenenado")?;
    println!(
        "stac: {} ítems; días con datos en la grilla: {}; grilla EPSG:{} {}×{} px",
        rep.items,
        rep.days.len(),
        rep.epsg,
        rep.size.0,
        rep.size.1
    );
    for w in &rep.warnings {
        println!("aviso: {w}");
    }
    std::fs::write(
        format!("{}.items.json", a.out),
        serde_json::to_string_pretty(&rep.manifest)?,
    )?;
    let (read, reqs) = rep.io_totals();
    let mib = |b: u64| b as f64 / 1048576.0;
    println!(
        "listo: {} ({} bloques) en {:.2?} (total {:.2?}); leídos {:.1} MiB en {reqs} pedidos",
        r.path.display(),
        r.blocks,
        r.elapsed,
        t0.elapsed(),
        mib(read)
    );
    println!(
        "memoria: presupuesto {} MiB; pico reservado {:.1} MiB; pico real del heap durante el cálculo {:.1} MiB",
        a.budget_mib,
        mib(engine.memory_budget().peak()),
        mib(ALLOC.peak())
    );
    let cs = engine.tile_cache().stats();
    println!(
        "caché: {} teselas leídas, {} distintas: cada tesela se leyó {:.2} veces en promedio",
        cs.loads,
        cs.distinct,
        cs.loads as f64 / cs.distinct.max(1) as f64
    );
    println!("etapas: {:?}", r.stages);
    println!(
        "salida: {} bytes",
        Path::new(&a.out).metadata().map(|m| m.len()).unwrap_or(0)
    );
    Ok(())
}
