// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Grafo diferido de operaciones ráster.
//!
//! Un [`Raster`] describe un cálculo; declararlo no lee ni calcula nada.
//! [`map_job`] lo compila a un [`MapJob`] del motor:
//!
//! - **Fusión:** cada cadena de operaciones por píxel (aritmética,
//!   comparaciones, [`Raster::select`], [`Raster::is_in`], funciones
//!   [`PixelFn`] y reducciones [`Reducer`]) se evalúa fila por fila con
//!   registros del ancho de una fila. No hay intermedios del tamaño del bloque
//!   (medido en `docs/BENCHMARKS.md`).
//! - **Halos:** una operación focal ([`FocalKernel`]) se materializa sobre su
//!   región ampliada por su radio. Los radios anidados se suman y las fuentes
//!   se leen con ese halo, recortado al ráster. Fuera del ráster el valor es
//!   NaN (sin dato).
//! - **Subexpresiones comunes:** un mismo nodo usado varias veces (por
//!   ejemplo, una banda en NDVI) se evalúa una vez por fila.
//! - **Memoria:** el costo temporal por bloque (registros, áreas focales) se
//!   declara al motor, que lo reserva antes de lanzar el bloque.
//!
//! Semántica de valores: todo se calcula en `f64` en unidades físicas
//! (`DN · escala + desplazamiento` de cada banda); el nodata de las fuentes
//! pasa a NaN y NaN se propaga. Los resultados no finitos (división por cero,
//! desbordes) pasan a NaN. Las comparaciones y la lógica devuelven 1 o 0, y
//! NaN si algún operando es NaN.

use std::collections::HashMap;
use std::fmt;
use std::ops::{Add, Div, Mul, Neg, Sub};
use std::sync::Arc;

use ndarray::{Array2, ArrayView2, ArrayViewMut1, ArrayViewMut2, Axis, Slice};

use crate::block::{Block, BlockData};
use crate::cancel::CancelToken;
use crate::dtype::{DType, Element};
use crate::engine::{BlockSink, BlockSource, MapFn, MapJob, ScratchFn};
use crate::error::{FloRastError, Result};
use crate::grid::Window;
use crate::spec::ScaleOffset;
use crate::with_block;

/// Función por píxel definida por el usuario (se fusiona con las demás).
pub trait PixelFn: Send + Sync {
    /// Nombre para mensajes y depuración.
    fn name(&self) -> String;
    /// Calcula `out[i] = f(x[i])`. `x` puede contener NaN (sin dato).
    fn apply(&self, x: &[f64], out: &mut [f64]);
}

/// Contexto de una operación focal.
#[derive(Debug, Clone, Copy)]
pub struct FocalCtx<'a> {
    /// Tamaño de píxel `(x, y)` en unidades del CRS (siempre positivo).
    pub pixel_size: (f64, f64),
    /// Token de cancelación: consultarlo al menos una vez por fila.
    pub cancel: &'a CancelToken,
}

/// Operación focal (vecindario cuadrado de radio fijo).
pub trait FocalKernel: Send + Sync {
    /// Nombre para mensajes y depuración.
    fn name(&self) -> String;
    /// Radio del vecindario en píxeles (el halo que necesita).
    fn radius(&self) -> usize;
    /// Calcula `out` (`h × w`) a partir de `input` (`(h + 2r) × (w + 2r)`,
    /// con NaN fuera del ráster y donde no hay dato).
    fn apply(
        &self,
        input: ArrayView2<'_, f64>,
        out: ArrayViewMut2<'_, f64>,
        ctx: &FocalCtx<'_>,
    ) -> Result<()>;
}

/// Reducción por píxel de varias entradas (p. ej. temporal).
pub trait Reducer: Send + Sync {
    /// Nombre para mensajes y depuración.
    fn name(&self) -> String;
    /// Reduce los valores válidos (sin NaN) de un píxel, en el orden de las
    /// entradas; puede reordenarlos. `valid` puede estar vacío.
    fn reduce(&self, valid: &mut [f64]) -> f64;
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum UnOp {
    Neg,
    Abs,
    Sqrt,
    Ln,
    Exp,
    Not,
    IsNan,
    FillNan(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Pow,
    Min,
    Max,
    Lt,
    Le,
    Gt,
    Ge,
    Eq,
    Ne,
    And,
    Or,
}

enum Node {
    Source {
        src: Arc<dyn BlockSource>,
        band: usize,
    },
    Const(f64),
    Unary(UnOp, Raster),
    Binary(BinOp, Raster, Raster),
    Select(Raster, Raster, Raster),
    IsIn(Raster, Arc<[f64]>),
    Pixel(Arc<dyn PixelFn>, Raster),
    Focal(Arc<dyn FocalKernel>, Raster),
    Reduce(Arc<dyn Reducer>, Vec<Raster>),
}

/// Expresión ráster diferida. Clonar es barato (comparte el nodo).
#[derive(Clone)]
pub struct Raster(Arc<Node>);

impl Raster {
    fn node(n: Node) -> Self {
        Self(Arc::new(n))
    }

    /// Banda `band` (desde 0) de una fuente, en unidades físicas.
    pub fn source(src: Arc<dyn BlockSource>, band: usize) -> Result<Self> {
        let bands = src.spec().bands;
        if band >= bands {
            return Err(FloRastError::InvalidInput(format!(
                "banda {band} fuera de rango: la fuente tiene {bands}"
            )));
        }
        Ok(Self::node(Node::Source { src, band }))
    }

    /// Valor constante en todo el ráster.
    pub fn constant(v: f64) -> Self {
        Self::node(Node::Const(v))
    }

    fn un(&self, op: UnOp) -> Self {
        Self::node(Node::Unary(op, self.clone()))
    }

    fn bin(&self, op: BinOp, o: impl Into<Raster>) -> Self {
        Self::node(Node::Binary(op, self.clone(), o.into()))
    }

    /// Valor absoluto.
    pub fn abs(&self) -> Self {
        self.un(UnOp::Abs)
    }
    /// Raíz cuadrada (NaN para negativos).
    pub fn sqrt(&self) -> Self {
        self.un(UnOp::Sqrt)
    }
    /// Logaritmo natural (NaN para valores ≤ 0).
    pub fn ln(&self) -> Self {
        self.un(UnOp::Ln)
    }
    /// Exponencial.
    pub fn exp(&self) -> Self {
        self.un(UnOp::Exp)
    }
    /// Potencia `self^o`.
    pub fn pow(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::Pow, o)
    }
    /// Mínimo de dos valores (NaN si alguno es NaN).
    pub fn minimum(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::Min, o)
    }
    /// Máximo de dos valores (NaN si alguno es NaN).
    pub fn maximum(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::Max, o)
    }
    /// `self < o` → 1 o 0.
    pub fn less_than(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::Lt, o)
    }
    /// `self ≤ o` → 1 o 0.
    pub fn less_equal(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::Le, o)
    }
    /// `self > o` → 1 o 0.
    pub fn greater_than(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::Gt, o)
    }
    /// `self ≥ o` → 1 o 0.
    pub fn greater_equal(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::Ge, o)
    }
    /// `self == o` → 1 o 0.
    pub fn equals(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::Eq, o)
    }
    /// `self ≠ o` → 1 o 0.
    pub fn not_equals(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::Ne, o)
    }
    /// Y lógico (distinto de 0 es verdadero).
    pub fn and(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::And, o)
    }
    /// O lógico (distinto de 0 es verdadero).
    pub fn or(&self, o: impl Into<Raster>) -> Self {
        self.bin(BinOp::Or, o)
    }
    /// No lógico.
    pub fn logical_not(&self) -> Self {
        self.un(UnOp::Not)
    }
    /// 1 donde no hay dato, 0 donde hay (nunca NaN).
    pub fn is_nodata(&self) -> Self {
        self.un(UnOp::IsNan)
    }
    /// Reemplaza la falta de dato por `v`.
    pub fn fill_nodata(&self, v: f64) -> Self {
        self.un(UnOp::FillNan(v))
    }
    /// 1 si el valor está en `values`, 0 si no (NaN sin dato).
    pub fn is_in(&self, values: &[f64]) -> Self {
        Self::node(Node::IsIn(self.clone(), values.into()))
    }
    /// `cond ≠ 0 ? a : b` píxel a píxel (NaN donde `cond` es NaN).
    pub fn select(cond: &Raster, a: impl Into<Raster>, b: impl Into<Raster>) -> Self {
        Self::node(Node::Select(cond.clone(), a.into(), b.into()))
    }
    /// Conserva el valor donde `keep ≠ 0`; sin dato en el resto.
    pub fn mask(&self, keep: &Raster) -> Self {
        Self::select(keep, self.clone(), f64::NAN)
    }
    /// Aplica una función por píxel.
    pub fn map_pixels(&self, f: Arc<dyn PixelFn>) -> Self {
        Self::node(Node::Pixel(f, self.clone()))
    }
    /// Aplica una operación focal.
    pub fn focal(&self, k: Arc<dyn FocalKernel>) -> Self {
        Self::node(Node::Focal(k, self.clone()))
    }
    /// Reduce varias entradas píxel a píxel (p. ej. una serie temporal).
    pub fn reduce(inputs: &[Raster], r: Arc<dyn Reducer>) -> Result<Self> {
        if inputs.is_empty() {
            return Err(FloRastError::InvalidInput(format!(
                "la reducción {} no tiene entradas",
                r.name()
            )));
        }
        Ok(Self::node(Node::Reduce(r, inputs.to_vec())))
    }
}

impl From<f64> for Raster {
    fn from(v: f64) -> Self {
        Self::constant(v)
    }
}

impl From<&Raster> for Raster {
    fn from(r: &Raster) -> Self {
        r.clone()
    }
}

macro_rules! arith {
    ($tr:ident, $m:ident, $op:ident) => {
        impl<T: Into<Raster>> $tr<T> for Raster {
            type Output = Raster;
            fn $m(self, o: T) -> Raster {
                self.bin(BinOp::$op, o)
            }
        }
        impl<T: Into<Raster>> $tr<T> for &Raster {
            type Output = Raster;
            fn $m(self, o: T) -> Raster {
                self.bin(BinOp::$op, o)
            }
        }
        impl $tr<Raster> for f64 {
            type Output = Raster;
            fn $m(self, o: Raster) -> Raster {
                Raster::constant(self).bin(BinOp::$op, o)
            }
        }
        impl $tr<&Raster> for f64 {
            type Output = Raster;
            fn $m(self, o: &Raster) -> Raster {
                Raster::constant(self).bin(BinOp::$op, o)
            }
        }
    };
}
arith!(Add, add, Add);
arith!(Sub, sub, Sub);
arith!(Mul, mul, Mul);
arith!(Div, div, Div);

impl Neg for Raster {
    type Output = Raster;
    fn neg(self) -> Raster {
        self.un(UnOp::Neg)
    }
}

impl Neg for &Raster {
    type Output = Raster;
    fn neg(self) -> Raster {
        self.un(UnOp::Neg)
    }
}

impl fmt::Debug for Raster {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &*self.0 {
            Node::Source { band, .. } => write!(f, "fuente[{band}]"),
            Node::Const(v) => write!(f, "{v}"),
            Node::Unary(op, a) => write!(f, "{op:?}({a:?})"),
            Node::Binary(op, a, b) => write!(f, "{op:?}({a:?}, {b:?})"),
            Node::Select(c, a, b) => write!(f, "Select({c:?}, {a:?}, {b:?})"),
            Node::IsIn(a, v) => write!(f, "IsIn({a:?}, {v:?})"),
            Node::Pixel(p, a) => write!(f, "{}({a:?})", p.name()),
            Node::Focal(k, a) => write!(f, "{}({a:?})", k.name()),
            Node::Reduce(r, v) => write!(f, "{}({} entradas)", r.name(), v.len()),
        }
    }
}

// ---------------------------------------------------------------------------
// Compilación
// ---------------------------------------------------------------------------

#[derive(Clone)]
enum Instr {
    Load {
        dst: usize,
        input: usize,
        band: usize,
        so: ScaleOffset,
        nodata: Option<f64>,
    },
    Mat {
        dst: usize,
        stage: usize,
    },
    Const {
        dst: usize,
        v: f64,
    },
    Un {
        dst: usize,
        op: UnOp,
        a: usize,
    },
    Bin {
        dst: usize,
        op: BinOp,
        a: usize,
        b: usize,
    },
    Select {
        dst: usize,
        c: usize,
        a: usize,
        b: usize,
    },
    IsIn {
        dst: usize,
        a: usize,
        set: Arc<[f64]>,
    },
    Pixel {
        dst: usize,
        f: Arc<dyn PixelFn>,
        a: usize,
    },
    Reduce {
        dst: usize,
        r: Arc<dyn Reducer>,
        args: Vec<usize>,
    },
}

/// Programa por filas: instrucciones sobre registros del ancho de una fila,
/// más las etapas focales que se materializan antes.
struct Program {
    instrs: Vec<Instr>,
    nregs: usize,
    outputs: Vec<usize>,
    stages: Vec<FocalStage>,
}

struct FocalStage {
    kernel: Arc<dyn FocalKernel>,
    child: Program,
}

struct Compiler<'a> {
    inputs: &'a mut Vec<Arc<dyn BlockSource>>,
    prog: Program,
    memo: HashMap<*const Node, usize>,
}

impl<'a> Compiler<'a> {
    fn new(inputs: &'a mut Vec<Arc<dyn BlockSource>>) -> Self {
        Self {
            inputs,
            prog: Program {
                instrs: Vec::new(),
                nregs: 0,
                outputs: Vec::new(),
                stages: Vec::new(),
            },
            memo: HashMap::new(),
        }
    }

    fn reg(&mut self) -> usize {
        self.prog.nregs += 1;
        self.prog.nregs - 1
    }

    fn input(&mut self, src: &Arc<dyn BlockSource>) -> usize {
        let key = Arc::as_ptr(src) as *const ();
        if let Some(i) = self
            .inputs
            .iter()
            .position(|s| Arc::as_ptr(s) as *const () == key)
        {
            return i;
        }
        self.inputs.push(Arc::clone(src));
        self.inputs.len() - 1
    }

    fn compile(&mut self, r: &Raster) -> usize {
        let key = Arc::as_ptr(&r.0);
        if let Some(&reg) = self.memo.get(&key) {
            return reg;
        }
        let instr = match &*r.0 {
            Node::Source { src, band } => {
                let input = self.input(src);
                let spec = src.spec();
                Instr::Load {
                    dst: self.reg(),
                    input,
                    band: *band,
                    so: spec.scale_offset.get(*band).copied().unwrap_or_default(),
                    nodata: spec.nodata,
                }
            }
            Node::Const(v) => Instr::Const {
                dst: self.reg(),
                v: *v,
            },
            Node::Unary(op, a) => {
                let a = self.compile(a);
                Instr::Un {
                    dst: self.reg(),
                    op: *op,
                    a,
                }
            }
            Node::Binary(op, a, b) => {
                let a = self.compile(a);
                let b = self.compile(b);
                Instr::Bin {
                    dst: self.reg(),
                    op: *op,
                    a,
                    b,
                }
            }
            Node::Select(c, a, b) => {
                let c = self.compile(c);
                let a = self.compile(a);
                let b = self.compile(b);
                Instr::Select {
                    dst: self.reg(),
                    c,
                    a,
                    b,
                }
            }
            Node::IsIn(a, set) => {
                let a = self.compile(a);
                Instr::IsIn {
                    dst: self.reg(),
                    a,
                    set: Arc::clone(set),
                }
            }
            Node::Pixel(f, a) => {
                let a = self.compile(a);
                Instr::Pixel {
                    dst: self.reg(),
                    f: Arc::clone(f),
                    a,
                }
            }
            Node::Focal(k, a) => {
                let mut sub = Compiler::new(self.inputs);
                let out = sub.compile(a);
                sub.prog.outputs.push(out);
                let child = sub.prog;
                self.prog.stages.push(FocalStage {
                    kernel: Arc::clone(k),
                    child,
                });
                Instr::Mat {
                    dst: self.reg(),
                    stage: self.prog.stages.len() - 1,
                }
            }
            Node::Reduce(red, v) => {
                let args = v.iter().map(|x| self.compile(x)).collect();
                Instr::Reduce {
                    dst: self.reg(),
                    r: Arc::clone(red),
                    args,
                }
            }
        };
        let dst = dst_of(&instr);
        self.prog.instrs.push(instr);
        self.memo.insert(key, dst);
        dst
    }
}

fn dst_of(i: &Instr) -> usize {
    match i {
        Instr::Load { dst, .. }
        | Instr::Mat { dst, .. }
        | Instr::Const { dst, .. }
        | Instr::Un { dst, .. }
        | Instr::Bin { dst, .. }
        | Instr::Select { dst, .. }
        | Instr::IsIn { dst, .. }
        | Instr::Pixel { dst, .. }
        | Instr::Reduce { dst, .. } => *dst,
    }
}

impl Program {
    /// Halo total que necesita (radios focales anidados sumados).
    fn halo(&self) -> usize {
        self.stages
            .iter()
            .map(|s| s.kernel.radius() + s.child.halo())
            .max()
            .unwrap_or(0)
    }

    /// Cota de la memoria temporal (bytes) para evaluar una región `h × w`.
    fn scratch(&self, h: u64, w: u64) -> u64 {
        let max_args = self
            .instrs
            .iter()
            .map(|i| match i {
                Instr::Reduce { args, .. } => args.len() as u64,
                _ => 0,
            })
            .max()
            .unwrap_or(0);
        let regs = (self.nregs as u64 * w + max_args) * 8;
        let stages: u64 = self
            .stages
            .iter()
            .map(|s| {
                let r = 2 * s.kernel.radius() as u64;
                ((h + r) * (w + r) + h * w) * 8 + s.child.scratch(h + r, w + r)
            })
            .sum();
        regs + stages
    }

    fn uses_focal(&self) -> bool {
        !self.stages.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Evaluación
// ---------------------------------------------------------------------------

/// Filas entre consultas del token de cancelación.
const CANCEL_CHECK_ROWS: usize = 16;

struct EvalCtx<'a> {
    blocks: &'a [Block],
    /// Tamaño del ráster `(ancho, alto)`.
    bounds: (usize, usize),
    pixel_size: (f64, f64),
    cancel: &'a CancelToken,
}

fn oom(what: &str, bytes: usize) -> FloRastError {
    FloRastError::OutOfMemory {
        needed: bytes as u64,
        context: format!("{what} ({bytes} bytes): el sistema no pudo reservarlos"),
    }
}

fn try_vec(n: usize, fill: f64) -> Result<Vec<f64>> {
    let mut v = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|_| oom("un registro de evaluación", n * 8))?;
    v.resize(n, fill);
    Ok(v)
}

fn try_array2(rows: usize, cols: usize, fill: f64) -> Result<Array2<f64>> {
    let n = rows
        .checked_mul(cols)
        .ok_or_else(|| FloRastError::InvalidInput("área focal demasiado grande".into()))?;
    let mut v = Vec::new();
    v.try_reserve_exact(n)
        .map_err(|_| oom(&format!("un área focal de {rows}×{cols}"), n * 8))?;
    v.resize(n, fill);
    Array2::from_shape_vec((rows, cols), v)
        .map_err(|e| FloRastError::internal(format!("forma de área focal: {e}")))
}

#[inline]
fn finite(v: f64) -> f64 {
    if v.is_finite() { v } else { f64::NAN }
}

#[inline]
fn truth(v: bool) -> f64 {
    if v { 1.0 } else { 0.0 }
}

fn load_row<T: Element>(
    row: ndarray::ArrayView1<'_, T>,
    out: &mut [f64],
    so: ScaleOffset,
    nodata: Option<f64>,
) {
    let identity = so.scale == 1.0 && so.offset == 0.0;
    match nodata {
        Some(nd) if !nd.is_nan() => {
            for (o, v) in out.iter_mut().zip(row.iter()) {
                let x = v.to_f64();
                *o = if x == nd {
                    f64::NAN
                } else if identity {
                    x
                } else {
                    x * so.scale + so.offset
                };
            }
        }
        _ => {
            for (o, v) in out.iter_mut().zip(row.iter()) {
                let x = v.to_f64();
                *o = if identity {
                    x
                } else {
                    x * so.scale + so.offset
                };
            }
        }
    }
}

fn unary(op: UnOp, a: &[f64], d: &mut [f64]) {
    macro_rules! each {
        (|$x:ident| $e:expr) => {
            for (o, &$x) in d.iter_mut().zip(a) {
                *o = $e;
            }
        };
    }
    match op {
        UnOp::Neg => each!(|x| -x),
        UnOp::Abs => each!(|x| x.abs()),
        UnOp::Sqrt => each!(|x| finite(x.sqrt())),
        UnOp::Ln => each!(|x| finite(x.ln())),
        UnOp::Exp => each!(|x| finite(x.exp())),
        UnOp::Not => each!(|x| if x.is_nan() {
            f64::NAN
        } else {
            truth(x == 0.0)
        }),
        UnOp::IsNan => each!(|x| truth(x.is_nan())),
        UnOp::FillNan(v) => each!(|x| if x.is_nan() { v } else { x }),
    }
}

fn binary(op: BinOp, a: &[f64], b: &[f64], d: &mut [f64]) {
    macro_rules! each {
        (|$x:ident, $y:ident| $e:expr) => {
            for ((o, &$x), &$y) in d.iter_mut().zip(a).zip(b) {
                *o = $e;
            }
        };
    }
    macro_rules! cmp {
        (|$x:ident, $y:ident| $e:expr) => {
            each!(|$x, $y| if $x.is_nan() || $y.is_nan() {
                f64::NAN
            } else {
                truth($e)
            })
        };
    }
    match op {
        BinOp::Add => each!(|x, y| finite(x + y)),
        BinOp::Sub => each!(|x, y| finite(x - y)),
        BinOp::Mul => each!(|x, y| finite(x * y)),
        BinOp::Div => each!(|x, y| finite(x / y)),
        BinOp::Pow => each!(|x, y| finite(x.powf(y))),
        BinOp::Min => each!(|x, y| if x.is_nan() || y.is_nan() {
            f64::NAN
        } else {
            x.min(y)
        }),
        BinOp::Max => each!(|x, y| if x.is_nan() || y.is_nan() {
            f64::NAN
        } else {
            x.max(y)
        }),
        BinOp::Lt => cmp!(|x, y| x < y),
        BinOp::Le => cmp!(|x, y| x <= y),
        BinOp::Gt => cmp!(|x, y| x > y),
        BinOp::Ge => cmp!(|x, y| x >= y),
        BinOp::Eq => cmp!(|x, y| x == y),
        BinOp::Ne => cmp!(|x, y| x != y),
        BinOp::And => cmp!(|x, y| x != 0.0 && y != 0.0),
        BinOp::Or => cmp!(|x, y| x != 0.0 || y != 0.0),
    }
}

/// Evalúa `p` sobre `region` (coordenadas del ráster) y entrega cada fila con
/// `emit(fila_relativa, registros, salidas)`.
fn run(
    p: &Program,
    region: Window,
    ctx: &EvalCtx<'_>,
    mut emit: impl FnMut(usize, &[Vec<f64>], &[usize]) -> Result<()>,
) -> Result<()> {
    let mats = p
        .stages
        .iter()
        .map(|st| materialize(st, region, ctx))
        .collect::<Result<Vec<_>>>()?;
    let w = region.width;
    let mut regs = (0..p.nregs)
        .map(|_| try_vec(w, f64::NAN))
        .collect::<Result<Vec<_>>>()?;
    let mut vals: Vec<f64> = Vec::new();
    for y in 0..region.height {
        if y % CANCEL_CHECK_ROWS == 0 {
            ctx.cancel.check()?;
        }
        let row = region.row + y;
        for ins in &p.instrs {
            let dst = dst_of(ins);
            let mut d = std::mem::take(&mut regs[dst]);
            exec(
                ins, &mut d, &regs, row, region.col, y, &mats, ctx, &mut vals,
            )?;
            regs[dst] = d;
        }
        emit(y, &regs, &p.outputs)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn exec(
    ins: &Instr,
    d: &mut [f64],
    regs: &[Vec<f64>],
    row: usize,
    col: usize,
    y: usize,
    mats: &[Array2<f64>],
    ctx: &EvalCtx<'_>,
    vals: &mut Vec<f64>,
) -> Result<()> {
    let w = d.len();
    match ins {
        Instr::Load {
            input,
            band,
            so,
            nodata,
            ..
        } => {
            let b = ctx
                .blocks
                .get(*input)
                .ok_or_else(|| FloRastError::internal("entrada del grafo ausente"))?;
            let bw = b.window;
            if row < bw.row
                || row >= bw.row + bw.height
                || col < bw.col
                || col + w > bw.col + bw.width
            {
                return Err(FloRastError::internal(format!(
                    "fila {row}, columnas {col}..{} fuera del bloque de entrada {bw:?}",
                    col + w
                )));
            }
            let (r, c0) = (row - bw.row, col - bw.col);
            with_block!(&b.data, a => load_row(
                a.index_axis(Axis(0), *band)
                    .index_axis_move(Axis(0), r)
                    .slice_axis_move(Axis(0), Slice::from(c0..c0 + w)),
                d,
                *so,
                *nodata,
            ));
        }
        Instr::Mat { stage, .. } => {
            let m = mats
                .get(*stage)
                .ok_or_else(|| FloRastError::internal("etapa focal ausente"))?;
            for (o, v) in d.iter_mut().zip(m.row(y).iter()) {
                *o = *v;
            }
        }
        Instr::Const { v, .. } => d.fill(*v),
        Instr::Un { op, a, .. } => unary(*op, &regs[*a], d),
        Instr::Bin { op, a, b, .. } => binary(*op, &regs[*a], &regs[*b], d),
        Instr::Select { c, a, b, .. } => {
            for (i, o) in d.iter_mut().enumerate() {
                let cv = regs[*c][i];
                *o = if cv.is_nan() {
                    f64::NAN
                } else if cv != 0.0 {
                    regs[*a][i]
                } else {
                    regs[*b][i]
                };
            }
        }
        Instr::IsIn { a, set, .. } => {
            for (o, &x) in d.iter_mut().zip(&regs[*a]) {
                *o = if x.is_nan() {
                    f64::NAN
                } else {
                    truth(set.contains(&x))
                };
            }
        }
        Instr::Pixel { f, a, .. } => f.apply(&regs[*a], d),
        Instr::Reduce { r, args, .. } => {
            for (i, o) in d.iter_mut().enumerate() {
                vals.clear();
                vals.extend(args.iter().map(|&k| regs[k][i]).filter(|v| !v.is_nan()));
                *o = r.reduce(vals);
            }
        }
    }
    Ok(())
}

/// Materializa una etapa focal sobre `region`.
fn materialize(st: &FocalStage, region: Window, ctx: &EvalCtx<'_>) -> Result<Array2<f64>> {
    let r = st.kernel.radius();
    let (bw, bh) = ctx.bounds;
    let mut padded = try_array2(region.height + 2 * r, region.width + 2 * r, f64::NAN)?;
    // Parte de la región ampliada que cae dentro del ráster.
    let c0 = region.col.saturating_sub(r);
    let r0 = region.row.saturating_sub(r);
    let c1 = (region.col + region.width + r).min(bw);
    let r1 = (region.row + region.height + r).min(bh);
    let inner = Window::new(c0, r0, c1 - c0, r1 - r0);
    // Desplazamiento de `inner` dentro de `padded` (cuyo origen es region − r).
    let off_r = r0 + r - region.row;
    let off_c = c0 + r - region.col;
    run(&st.child, inner, ctx, |y, regs, outs| {
        let src = outs
            .first()
            .and_then(|&o| regs.get(o))
            .ok_or_else(|| FloRastError::internal("salida focal ausente"))?;
        let mut dst = padded
            .row_mut(off_r + y)
            .slice_axis_move(Axis(0), Slice::from(off_c..off_c + inner.width));
        for (o, v) in dst.iter_mut().zip(src.iter()) {
            *o = *v;
        }
        Ok(())
    })?;
    let mut out = try_array2(region.height, region.width, f64::NAN)?;
    st.kernel.apply(
        padded.view(),
        out.view_mut(),
        &FocalCtx {
            pixel_size: ctx.pixel_size,
            cancel: ctx.cancel,
        },
    )?;
    Ok(out)
}

fn write_row<T: Element>(
    mut row: ArrayViewMut1<'_, T>,
    vals: &[f64],
    float: bool,
    nodata: Option<f64>,
    dtype: DType,
) -> Result<()> {
    for (o, &v) in row.iter_mut().zip(vals) {
        *o = if v.is_nan() {
            match nodata {
                Some(nd) => T::from_f64(nd),
                None if float => T::from_f64(f64::NAN),
                None => {
                    return Err(FloRastError::InvalidInput(format!(
                        "el resultado tiene píxeles sin dato y la salida {dtype:?} no declara \
                         nodata: declare un valor nodata o use una salida f32/f64"
                    )));
                }
            }
        } else if float {
            T::from_f64(v)
        } else {
            // Enteros: redondeo al más cercano y saturación al rango del tipo.
            T::from_f64(v.round())
        };
    }
    Ok(())
}

fn alloc_output(dtype: DType, bands: usize, rows: usize, cols: usize) -> Result<BlockData> {
    match dtype {
        DType::U8 => BlockData::try_filled::<u8>(bands, rows, cols, 0),
        DType::U16 => BlockData::try_filled::<u16>(bands, rows, cols, 0),
        DType::I16 => BlockData::try_filled::<i16>(bands, rows, cols, 0),
        DType::U32 => BlockData::try_filled::<u32>(bands, rows, cols, 0),
        DType::I32 => BlockData::try_filled::<i32>(bands, rows, cols, 0),
        DType::F32 => BlockData::try_filled::<f32>(bands, rows, cols, 0.0),
        DType::F64 => BlockData::try_filled::<f64>(bands, rows, cols, 0.0),
    }
}

/// Resumen de un grafo compilado (para pruebas y diagnóstico).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphInfo {
    /// Fuentes distintas que se leen.
    pub inputs: usize,
    /// Registros (fila) del programa principal.
    pub registers: usize,
    /// Etapas focales en todos los niveles.
    pub focal_stages: usize,
    /// Halo con que se leen las fuentes.
    pub halo: usize,
}

fn count_stages(p: &Program) -> usize {
    p.stages.iter().map(|s| 1 + count_stages(&s.child)).sum()
}

/// Compila `outputs` (una por banda de salida) y crea el trabajo que escribe
/// en `sink`. Las fuentes deben estar en la grilla de la salida.
///
/// Valores de salida: los flotantes se guardan tal cual (NaN, o el nodata de
/// la salida si es un número); los enteros se redondean al más cercano y se
/// saturan al rango del tipo, y la falta de dato se escribe como el nodata de
/// la salida (si no tiene, es un error).
pub fn map_job(outputs: &[Raster], sink: Box<dyn BlockSink>) -> Result<(MapJob, GraphInfo)> {
    let spec = sink.spec().clone();
    if outputs.len() != spec.bands {
        return Err(FloRastError::InvalidInput(format!(
            "el grafo tiene {} salidas y el destino {} bandas",
            outputs.len(),
            spec.bands
        )));
    }
    let mut inputs = Vec::new();
    let mut c = Compiler::new(&mut inputs);
    for o in outputs {
        let r = c.compile(o);
        c.prog.outputs.push(r);
    }
    let prog = c.prog;
    let halo = prog.halo();
    let t = spec.transform.0;
    let pixel_size = (t[1].hypot(t[4]), t[2].hypot(t[5]));
    if prog.uses_focal() && !(pixel_size.0 > 0.0 && pixel_size.1 > 0.0) {
        return Err(FloRastError::InvalidInput(
            "las operaciones focales necesitan una georreferencia con tamaño de píxel".into(),
        ));
    }
    let info = GraphInfo {
        inputs: inputs.len(),
        registers: prog.nregs,
        focal_stages: count_stages(&prog),
        halo,
    };
    let prog = Arc::new(prog);
    let (dtype, nodata, bands) = (spec.dtype, spec.nodata, spec.bands);
    let float = dtype.is_float();
    let bounds = (spec.width, spec.height);
    let p2 = Arc::clone(&prog);
    let map: MapFn = Arc::new(move |blocks, bctx| {
        let ctx = EvalCtx {
            blocks,
            bounds,
            pixel_size,
            cancel: bctx.cancel,
        };
        let w = bctx.window;
        let mut out = alloc_output(dtype, bands, w.height, w.width)?;
        run(&p2, w, &ctx, |y, regs, outs| {
            for (band, &reg) in outs.iter().enumerate() {
                let vals = &regs[reg];
                with_block!(&mut out, a => write_row(
                    a.index_axis_mut(Axis(0), band).index_axis_move(Axis(0), y),
                    vals,
                    float,
                    nodata,
                    dtype
                ))?;
            }
            Ok(())
        })?;
        Ok(out)
    });
    let p3 = Arc::clone(&prog);
    let scratch: ScratchFn = Arc::new(move |w: Window| p3.scratch(w.height as u64, w.width as u64));
    let job = MapJob::new(inputs, map, sink)?
        .with_halo(halo)
        .with_scratch(scratch);
    Ok((job, info))
}
