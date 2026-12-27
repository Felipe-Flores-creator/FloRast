// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Máquina de vectores de soporte (SVM) para clasificar píxeles, en Rust puro.
//!
//! Una clase contra el resto, con SMO y elección del par de segundo orden
//! (Fan, Chen y Lin, 2005), el mismo problema que resuelve libsvm. Las
//! variables se normalizan con la media y la desviación de la muestra.
//!
//! - **Memoria fija**: las filas del kernel son las mismas para todas las
//!   clases, así que comparten una caché de tamaño fijo, reservada al empezar.
//! - **Determinista**: no hay sorteos, y la caché no cambia los valores.
//! - **Cancelable** en cada paso.
//! - **Probabilidades**: softmax con una sola escala ([`Svm::calibrate`]). Con
//!   una escala común la más probable es siempre la clase elegida.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use florast_core::{CancelToken, ComputePool, FloRastError, MemoryBudget, Reservation, Result};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use ndarray::ArrayView1;

use crate::sampling::SampleSet;

/// Tope de la caché de filas del kernel (bytes).
const CACHE: u64 = 256 << 20;
/// Curvatura mínima, como en libsvm (píxeles repetidos).
const TAU: f64 = 1e-12;

/// Kernel de un [`Svm`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kernel {
    /// Producto punto: una frontera plana por clase.
    Linear,
    /// `exp(−gamma · distancia²)`.
    Rbf {
        /// Mayor = frontera más detallada.
        gamma: f64,
    },
}

/// Opciones de [`Svm::train`].
#[derive(Debug, Clone, PartialEq)]
pub struct SvmOptions {
    /// `true` = RBF; `false` = lineal.
    pub rbf: bool,
    /// Costo de los errores: mayor = se ajusta más a la muestra.
    pub c: f64,
    /// Parámetro de RBF; `None` = 1 / número de variables.
    pub gamma: Option<f64>,
    /// Tolerancia para terminar (libsvm usa 1e-3).
    pub tolerance: f64,
    /// Peso de cada clase; `None` = todas 1.
    pub class_weights: Option<Vec<f32>>,
}

/// SVM entrenada.
#[derive(Debug, Clone, PartialEq)]
pub struct Svm {
    pub(crate) kernel: Kernel,
    /// Media y desviación de cada variable.
    pub(crate) mean: Vec<f32>,
    pub(crate) std: Vec<f32>,
    /// Sesgo de cada clase.
    pub(crate) bias: Vec<f32>,
    /// RBF: vectores de soporte normalizados, uno por fila. Lineal: vacío.
    pub(crate) vectors: Vec<f32>,
    /// RBF: por vector, el coeficiente de cada clase. Lineal: por variable,
    /// el peso en cada clase.
    pub(crate) coef: Vec<f32>,
    /// Escala del softmax; `None` = sin probabilidades.
    pub(crate) scale: Option<f64>,
}

/// Muestra normalizada, por filas.
struct Points {
    x: Vec<f32>,
    p: usize,
    kernel: Kernel,
}

fn dot(a: &[f32], b: &[f32]) -> f64 {
    a.iter()
        .zip(b)
        .map(|(a, b)| f64::from(*a) * f64::from(*b))
        .sum()
}

fn distance2(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| (a - b) * (a - b)).sum()
}

impl Points {
    fn row(&self, i: usize) -> &[f32] {
        self.x.get(i * self.p..(i + 1) * self.p).unwrap_or(&[])
    }

    fn kernel_row(&self, i: usize) -> Arc<[f32]> {
        let a = self.row(i);
        let rows = self.x.chunks_exact(self.p);
        match self.kernel {
            Kernel::Linear => rows.map(|b| dot(a, b) as f32).collect(),
            Kernel::Rbf { gamma } => rows
                .map(|b| (-gamma * f64::from(distance2(a, b))).exp() as f32)
                .collect(),
        }
    }

    fn diagonal(&self, i: usize) -> f64 {
        match self.kernel {
            Kernel::Linear => dot(self.row(i), self.row(i)),
            Kernel::Rbf { .. } => 1.0,
        }
    }
}

/// Una fila del kernel y cuándo se usó por última vez.
type Used = (u64, Arc<[f32]>);

/// Filas del kernel ya calculadas: se descarta la que hace más que no se usa.
struct Rows {
    points: Points,
    capacity: usize,
    state: Mutex<(u64, HashMap<usize, Used>)>,
}

impl Rows {
    fn get(&self, i: usize) -> Result<Arc<[f32]>> {
        let poisoned = |_| FloRastError::internal("caché del kernel envenenada");
        {
            let mut s = self.state.lock().map_err(poisoned)?;
            s.0 += 1;
            let now = s.0;
            if let Some((used, row)) = s.1.get_mut(&i) {
                *used = now;
                return Ok(Arc::clone(row));
            }
        }
        // Fuera del candado: dos clases pueden calcular la misma fila a la
        // vez, pero ninguna espera a la otra.
        let row = self.points.kernel_row(i);
        let mut s = self.state.lock().map_err(poisoned)?;
        if s.1.len() >= self.capacity
            && let Some(old) =
                s.1.iter()
                    .min_by_key(|(_, (used, _))| *used)
                    .map(|(k, _)| *k)
        {
            s.1.remove(&old);
        }
        let now = s.0;
        s.1.insert(i, (now, Arc::clone(&row)));
        Ok(row)
    }
}

/// Solución de una clase contra el resto: `alpha·y`, sesgo y si convergió.
struct Solved {
    coef: Vec<f64>,
    bias: f64,
    converged: bool,
}

/// `min ½αᵀQα − Σα`, con `0 ≤ αᵢ ≤ cᵢ` y `Σ yᵢαᵢ = 0`.
fn solve(
    rows: &Rows,
    positive: &[bool],
    c: &[f64],
    tolerance: f64,
    cancel: &CancelToken,
) -> Result<Solved> {
    let n = positive.len();
    let sign = |t: usize| if positive[t] { 1.0 } else { -1.0 };
    let diagonal: Vec<f64> = (0..n).map(|t| rows.points.diagonal(t)).collect();
    let mut alpha = vec![0.0f64; n];
    // `v = −y·gradiente`: al terminar, el sesgo es su valor en los libres.
    let mut v: Vec<f64> = (0..n).map(sign).collect();
    let limit = (200 * n).max(1_000_000);
    let mut converged = false;
    let (mut top, mut bottom) = (0.0, 0.0);
    for _ in 0..limit {
        cancel.check()?;
        // `up`: α·y puede crecer; `low`: puede bajar.
        let up = |t: usize, a: &[f64]| if positive[t] { a[t] < c[t] } else { a[t] > 0.0 };
        let low = |t: usize, a: &[f64]| if positive[t] { a[t] > 0.0 } else { a[t] < c[t] };
        let mut first: Option<usize> = None;
        (top, bottom) = (f64::NEG_INFINITY, f64::INFINITY);
        for (t, &value) in v.iter().enumerate() {
            if value > top && up(t, &alpha) {
                (top, first) = (value, Some(t));
            }
            if value < bottom && low(t, &alpha) {
                bottom = value;
            }
        }
        let Some(i) = first else { break };
        if top - bottom < tolerance {
            converged = true;
            break;
        }
        let ki = rows.get(i)?;
        let (mut second, mut gain) = (None, 0.0);
        for t in 0..n {
            let b = top - v[t];
            if b > 0.0 && low(t, &alpha) {
                let a = (diagonal[i] + diagonal[t] - 2.0 * f64::from(ki[t])).max(TAU);
                if b * b / a > gain {
                    (second, gain) = (Some((t, b / a)), b * b / a);
                }
            }
        }
        let Some((j, step)) = second else { break };
        let kj = rows.get(j)?;
        let room_i = if positive[i] {
            c[i] - alpha[i]
        } else {
            alpha[i]
        };
        let room_j = if positive[j] {
            alpha[j]
        } else {
            c[j] - alpha[j]
        };
        let step = step.min(room_i).min(room_j);
        // En el borde se pone el valor exacto: si no, el redondeo lo dejaría
        // casi libre y volvería a elegirse.
        alpha[i] = match (positive[i], step >= room_i) {
            (true, true) => c[i],
            (false, true) => 0.0,
            _ => alpha[i] + sign(i) * step,
        };
        alpha[j] = match (positive[j], step >= room_j) {
            (true, true) => 0.0,
            (false, true) => c[j],
            _ => alpha[j] - sign(j) * step,
        };
        for ((v, a), b) in v.iter_mut().zip(ki.iter()).zip(kj.iter()) {
            *v -= step * (f64::from(*a) - f64::from(*b));
        }
    }
    let free: Vec<f64> = (0..n)
        .filter(|&t| alpha[t] > 0.0 && alpha[t] < c[t])
        .map(|t| v[t])
        .collect();
    let bias = if free.is_empty() {
        (top + bottom) / 2.0
    } else {
        free.iter().sum::<f64>() / free.len() as f64
    };
    Ok(Solved {
        coef: alpha.iter().enumerate().map(|(t, a)| a * sign(t)).collect(),
        bias,
        converged,
    })
}

impl Svm {
    /// Entrena con `data`, hasta `parallel` clases a la vez (no cambia el
    /// resultado). Devuelve también las clases que no llegaron a la
    /// tolerancia. `progress(hechas, total)` avisa las clases terminadas.
    #[allow(clippy::too_many_arguments)]
    pub async fn train(
        data: &SampleSet,
        classes: usize,
        o: &SvmOptions,
        compute: &ComputePool,
        parallel: usize,
        budget: &Arc<MemoryBudget>,
        cancel: &CancelToken,
        progress: &dyn Fn(usize, usize),
    ) -> Result<(Self, Vec<usize>)> {
        let bad = |m: String| Err(FloRastError::InvalidInput(m));
        let (n, p) = data.x.dim();
        let positive = |v: f64| v.is_finite() && v > 0.0;
        if !positive(o.c) || !positive(o.tolerance) || !o.gamma.is_none_or(positive) {
            return bad("`c` y `gamma` deben ser mayores que 0".into());
        }
        if p == 0 || classes < 2 || data.y.iter().any(|y| usize::from(*y) >= classes) {
            return bad("no hay píxeles de entrenamiento válidos".into());
        }
        if (0..classes).any(|k| !data.y.iter().any(|y| usize::from(*y) == k)) {
            return bad("hay clases sin píxeles de entrenamiento".into());
        }
        if let Some(w) = &o.class_weights
            && (w.len() != classes || w.iter().any(|v| !positive(f64::from(*v))))
        {
            return bad(format!(
                "`class_weights` necesita {classes} pesos mayores que 0, uno por clase"
            ));
        }
        // Con dos clases, una es el negativo exacto de la otra.
        let problems = if classes == 2 { 1 } else { classes };
        let parallel = parallel.clamp(1, problems);
        let row = (n * 4) as u64;
        // La muestra normalizada, y cinco vectores de trabajo por clase.
        let fixed = (n * p * 4) as u64 + (problems * n * 40) as u64;
        // Las dos filas en uso de cada clase pueden no estar en la caché.
        let in_use = 2 * parallel as u64 + 1;
        let mut capacity = (CACHE / row.max(1)).clamp(2, n.max(2) as u64);
        let _memory: Reservation = loop {
            let need = fixed + (capacity + in_use) * row;
            if let Some(m) = budget.try_reserve(need) {
                break m;
            }
            if capacity <= 2 {
                return Err(FloRastError::OutOfMemory {
                    needed: need,
                    context: "entrenar la SVM: baje `samples_per_class`".into(),
                });
            }
            capacity = (capacity / 2).max(2);
        };

        let (mean, std): (Vec<f32>, Vec<f32>) = data
            .x
            .columns()
            .into_iter()
            .map(|v| {
                let mean = v.iter().map(|x| f64::from(*x)).sum::<f64>() / n as f64;
                let var = v
                    .iter()
                    .map(|x| (f64::from(*x) - mean).powi(2))
                    .sum::<f64>();
                let std = (var / n as f64).sqrt() as f32;
                // Una variable constante no aporta: queda en 0.
                (mean as f32, if std > 0.0 { std } else { 1.0 })
            })
            .unzip();
        let kernel = if o.rbf {
            Kernel::Rbf {
                gamma: o.gamma.unwrap_or(1.0 / p as f64),
            }
        } else {
            Kernel::Linear
        };
        let x = data
            .x
            .outer_iter()
            .flat_map(|r| {
                let r = r.iter().zip(mean.iter().zip(&std));
                r.map(|(x, (m, s))| (x - m) / s).collect::<Vec<_>>()
            })
            .collect();
        let rows = Arc::new(Rows {
            points: Points { x, p, kernel },
            capacity: capacity as usize,
            state: Mutex::default(),
        });

        let mut running = FuturesUnordered::new();
        let mut solved: Vec<Option<Solved>> = (0..problems).map(|_| None).collect();
        let (mut next, mut done) = (0, 0);
        let mut failed = None;
        loop {
            while failed.is_none() && next < problems && running.len() < parallel {
                let k = next;
                next += 1;
                let positive: Vec<bool> = data.y.iter().map(|y| usize::from(*y) == k).collect();
                let c: Vec<f64> = data
                    .y
                    .iter()
                    .map(|y| {
                        let w = o.class_weights.as_ref();
                        let w = w.and_then(|w| w.get(usize::from(*y))).copied();
                        o.c * f64::from(w.unwrap_or(1.0))
                    })
                    .collect();
                let (rows, token, tolerance) = (Arc::clone(&rows), cancel.clone(), o.tolerance);
                running.push(async move {
                    let r = compute
                        .run(move || solve(&rows, &positive, &c, tolerance, &token))
                        .await;
                    (k, r)
                });
            }
            // Aunque una falle se espera a las demás: nada queda corriendo.
            let Some((k, r)) = running.next().await else {
                break;
            };
            match r {
                Ok(s) => {
                    solved[k] = Some(s);
                    done += 1;
                    progress(done, problems);
                }
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        if let Some(e) = failed {
            return Err(e);
        }
        let mut solved: Vec<Solved> = solved.into_iter().flatten().collect();
        let slow = (0..solved.len())
            .filter(|&k| !solved[k].converged)
            .collect();
        if let (2, [one]) = (classes, solved.as_slice()) {
            let other = Solved {
                coef: one.coef.iter().map(|v| -v).collect(),
                bias: -one.bias,
                converged: one.converged,
            };
            solved.push(other);
        }

        let used: Vec<usize> = (0..n)
            .filter(|&i| solved.iter().any(|s| s.coef[i] != 0.0))
            .collect();
        let points = &rows.points;
        let (vectors, coef) = if o.rbf {
            (
                used.iter().flat_map(|&i| points.row(i).to_vec()).collect(),
                used.iter()
                    .flat_map(|&i| solved.iter().map(move |s| s.coef[i] as f32))
                    .collect(),
            )
        } else {
            let mut w = vec![0.0f64; p * classes];
            for &i in &used {
                for (w, x) in w.chunks_exact_mut(classes).zip(points.row(i)) {
                    for (w, s) in w.iter_mut().zip(&solved) {
                        *w += s.coef[i] * f64::from(*x);
                    }
                }
            }
            (Vec::new(), w.into_iter().map(|v| v as f32).collect())
        };
        Ok((
            Self {
                kernel,
                mean,
                std,
                bias: solved.iter().map(|s| s.bias as f32).collect(),
                vectors,
                coef,
                scale: None,
            },
            slow,
        ))
    }

    /// Revisa un modelo que viene de un archivo.
    pub fn check(&self) -> std::result::Result<(), String> {
        let (p, k) = (self.mean.len(), self.bias.len());
        if p == 0 || k < 2 || self.std.len() != p {
            return Err("SVM vacía".into());
        }
        let rows = match self.kernel {
            Kernel::Linear if self.vectors.is_empty() => p,
            Kernel::Rbf { gamma } if gamma.is_finite() && gamma > 0.0 => self.vectors.len() / p,
            _ => return Err("el kernel de la SVM no es válido".into()),
        };
        if !self.vectors.len().is_multiple_of(p) || self.coef.len() != rows * k {
            return Err("los tensores de la SVM no tienen el largo esperado".into());
        }
        let all = [&self.mean, &self.std, &self.bias, &self.vectors, &self.coef];
        if all.iter().any(|t| t.iter().any(|v| !v.is_finite()))
            || self.std.iter().any(|s| *s <= 0.0)
            || self.scale.is_some_and(|s| !(s.is_finite() && s > 0.0))
        {
            return Err("la SVM tiene valores no válidos".into());
        }
        Ok(())
    }

    /// Memoria del modelo (bytes).
    pub fn bytes(&self) -> u64 {
        let n = 2 * self.mean.len() + self.bias.len() + self.vectors.len() + self.coef.len();
        4 * n as u64
    }

    /// Número de vectores de soporte (0 si es lineal).
    pub fn support(&self) -> usize {
        self.vectors.len() / self.mean.len().max(1)
    }

    /// Número de clases.
    pub fn classes(&self) -> usize {
        self.bias.len()
    }

    /// Número de variables.
    pub fn features(&self) -> usize {
        self.mean.len()
    }

    /// Si [`Svm::calibrate`] ya ajustó las probabilidades.
    pub fn has_probabilities(&self) -> bool {
        self.scale.is_some()
    }

    /// Distancia con signo a la frontera de cada clase, en `out`; gana la
    /// mayor. `x` trae todas las variables, finitas y sin normalizar.
    pub fn decision(&self, x: ArrayView1<'_, f32>, out: &mut [f64]) {
        let z = x.iter().zip(self.mean.iter().zip(&self.std));
        let z: Vec<f32> = z.map(|(x, (m, s))| (x - m) / s).collect();
        for (o, b) in out.iter_mut().zip(&self.bias) {
            *o = f64::from(*b);
        }
        let mut add = |k: f64, coef: &[f32]| {
            for (o, c) in out.iter_mut().zip(coef) {
                *o += k * f64::from(*c);
            }
        };
        let coef = self.coef.chunks_exact(self.bias.len());
        match self.kernel {
            Kernel::Linear => coef.zip(&z).for_each(|(c, z)| add(f64::from(*z), c)),
            Kernel::Rbf { gamma } => coef
                .zip(self.vectors.chunks_exact(z.len()))
                .for_each(|(c, v)| add((-gamma * f64::from(distance2(&z, v))).exp(), c)),
        }
    }

    /// Ajusta la escala de las probabilidades con píxeles que no se usaron
    /// para entrenar. Cada clase pesa según cuántos píxeles tenía
    /// (`available`), no según cuántos quedaron en la muestra.
    pub fn calibrate(&mut self, val: &SampleSet, cancel: &CancelToken) -> Result<()> {
        if val.y.is_empty() {
            return Ok(());
        }
        let k = self.classes();
        let mut d = vec![0.0; val.y.len() * k];
        for (x, d) in val.x.outer_iter().zip(d.chunks_exact_mut(k)) {
            cancel.check()?;
            self.decision(x, d);
        }
        let weight = |c: usize| match (val.available.get(c), val.counts.get(c)) {
            (Some(a), Some(n)) if *n > 0 => *a as f64 / *n as f64,
            _ => 1.0,
        };
        let loss = |log_scale: f64| -> f64 {
            let s = log_scale.exp();
            d.chunks_exact(k)
                .zip(&val.y)
                .map(|(d, y)| {
                    let top = d.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                    let sum: f64 = d.iter().map(|v| (s * (v - top)).exp()).sum();
                    let own = d.get(usize::from(*y)).copied().unwrap_or(top);
                    weight(usize::from(*y)) * (sum.ln() - s * (own - top))
                })
                .sum()
        };
        // La pérdida es convexa en la escala: basta una búsqueda por tercios.
        let (mut a, mut b) = (0.01f64.ln(), 100f64.ln());
        for _ in 0..40 {
            cancel.check()?;
            let (l, r) = (a + (b - a) / 3.0, b - (b - a) / 3.0);
            if loss(l) <= loss(r) {
                b = r;
            } else {
                a = l;
            }
        }
        self.scale = Some(((a + b) / 2.0).exp());
        Ok(())
    }

    /// Probabilidad de cada clase si hay escala; si no, [`Svm::decision`].
    pub fn predict(&self, x: ArrayView1<'_, f32>, out: &mut [f64]) {
        self.decision(x, out);
        if let Some(s) = self.scale {
            let top = out.iter().copied().fold(f64::NEG_INFINITY, f64::max);
            out.iter_mut().for_each(|v| *v = (s * (*v - top)).exp());
            let sum: f64 = out.iter().sum();
            out.iter_mut().for_each(|v| *v /= sum);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::forest::argmax;
    use crate::forest::tests::rings;
    use futures::executor::block_on;
    use ndarray::Array2;

    fn opts(rbf: bool) -> SvmOptions {
        SvmOptions {
            rbf,
            c: 10.0,
            gamma: None,
            tolerance: 1e-3,
            class_weights: None,
        }
    }

    fn fit(
        d: &SampleSet,
        k: usize,
        o: &SvmOptions,
        b: &Arc<MemoryBudget>,
    ) -> Result<(Svm, Vec<usize>)> {
        block_on(Svm::train(
            d,
            k,
            o,
            &ComputePool::inline(),
            2,
            b,
            &CancelToken::new(),
            &|_, _| {},
        ))
    }

    fn accuracy(m: &Svm, d: &SampleSet) -> f64 {
        let mut p = vec![0.0; m.classes()];
        let rows = d.x.outer_iter().zip(&d.y);
        let hit = rows.filter(|(x, y)| {
            m.predict(x.view(), &mut p);
            argmax(&p) == usize::from(**y)
        });
        hit.count() as f64 / d.y.len() as f64
    }

    #[test]
    fn four_points_have_a_known_solution() {
        // x = ±1, ±3: la frontera es x = 0 y el margen toca en ±1.
        let b = MemoryBudget::new(1 << 20);
        let x = Array2::from_shape_vec((4, 1), vec![-3.0, -1.0, 1.0, 3.0]).unwrap();
        let d = SampleSet::from_parts(x, vec![0, 0, 1, 1], b.try_reserve(0).unwrap());
        let (m, slow) = fit(&d, 2, &opts(false), &b).unwrap();
        assert!(slow.is_empty());
        let mut out = [0.0; 2];
        for v in [-2.0f32, -1.0, 0.0, 1.0, 5.0] {
            m.decision(ndarray::arr1(&[v]).view(), &mut out);
            assert!((out[1] - f64::from(v)).abs() < 1e-3, "{v}: {out:?}");
            assert!((out[0] + out[1]).abs() < 1e-6);
        }
        assert_eq!(b.used(), 0);
    }

    #[test]
    fn rbf_learns_rings_and_linear_cannot() {
        let b = MemoryBudget::new(64 << 20);
        let (train, test) = (rings(500, 1, &b), rings(500, 2, &b));
        let (rbf, slow) = fit(&train, 3, &opts(true), &b).unwrap();
        rbf.check().unwrap();
        assert!(slow.is_empty());
        assert!(accuracy(&rbf, &test) > 0.8, "{}", accuracy(&rbf, &test));
        let (line, _) = fit(&train, 3, &opts(false), &b).unwrap();
        line.check().unwrap();
        assert_eq!(line.support(), 0);
        assert!(accuracy(&line, &test) < 0.7);
        // Con una caché mínima se recalcula más, y sale lo mismo.
        let tiny = MemoryBudget::new(500 * (16 + 120 + 4 * 8));
        assert_eq!(rbf, fit(&train, 3, &opts(true), &tiny).unwrap().0);
        assert_eq!((b.used(), tiny.used()), (0, 0));
    }

    #[test]
    fn probabilities_never_change_the_class() {
        let b = MemoryBudget::new(64 << 20);
        let (mut m, _) = fit(&rings(300, 1, &b), 3, &opts(true), &b).unwrap();
        assert!(!m.has_probabilities());
        let test = rings(300, 3, &b);
        let plain = m.clone();
        m.calibrate(&rings(300, 2, &b), &CancelToken::new())
            .unwrap();
        assert!(m.has_probabilities());
        let (mut d, mut p) = ([0.0; 3], [0.0; 3]);
        // En promedio, la probabilidad de la elegida se parece a los aciertos.
        let mut sure = 0.0;
        for x in test.x.outer_iter() {
            plain.predict(x, &mut d);
            m.predict(x, &mut p);
            assert_eq!(argmax(&d), argmax(&p));
            assert!((p.iter().sum::<f64>() - 1.0).abs() < 1e-9);
            sure += p[argmax(&p)] / 300.0;
        }
        let right = accuracy(&m, &test);
        assert!((sure - right).abs() < 0.1, "{sure} {right}");
    }

    #[test]
    fn misuse_memory_and_cancel() {
        let b = MemoryBudget::new(64 << 20);
        let d = rings(200, 1, &b);
        for o in [
            SvmOptions {
                c: 0.0,
                ..opts(true)
            },
            SvmOptions {
                gamma: Some(f64::NAN),
                ..opts(true)
            },
            SvmOptions {
                class_weights: Some(vec![1.0]),
                ..opts(true)
            },
        ] {
            assert!(matches!(
                fit(&d, 3, &o, &b),
                Err(FloRastError::InvalidInput(_))
            ));
        }
        let small = MemoryBudget::new(1000);
        let r = fit(&d, 3, &opts(true), &small);
        assert!(matches!(r, Err(FloRastError::OutOfMemory { .. })));
        let cancel = CancelToken::new();
        cancel.cancel();
        let r = block_on(Svm::train(
            &d,
            3,
            &opts(true),
            &ComputePool::inline(),
            2,
            &b,
            &cancel,
            &|_, _| {},
        ));
        assert!(matches!(r, Err(FloRastError::Cancelled)));
        assert_eq!((b.used(), small.used()), (0, 0));
    }

    #[test]
    fn broken_models_are_rejected() {
        let b = MemoryBudget::new(64 << 20);
        let (m, _) = fit(&rings(100, 1, &b), 3, &opts(true), &b).unwrap();
        let broken = |change: fn(&mut Svm)| {
            let mut m = m.clone();
            change(&mut m);
            m.check().is_err()
        };
        assert!(broken(|m| m.std[0] = 0.0));
        assert!(broken(|m| m.coef[0] = f32::NAN));
        assert!(broken(|m| {
            m.coef.pop();
        }));
        assert!(broken(|m| {
            m.vectors.pop();
        }));
        assert!(broken(|m| m.kernel = Kernel::Linear));
        assert!(broken(|m| m.scale = Some(-1.0)));
    }
}
