// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Random Forest para clasificar píxeles, en Rust puro.
//!
//! Sigue a Breiman (2001) con los detalles de scikit-learn: cada árbol se
//! entrena con una muestra con reemplazo; en cada nodo se sortean `√p`
//! variables y se busca entre ellas la división exacta que más baja el
//! índice de Gini; la predicción es el promedio de las proporciones de clase
//! de las hojas.
//!
//! - **Determinista**: el sorteo de cada árbol sale de (semilla, número de
//!   árbol), así que el bosque es el mismo con cualquier número de hilos.
//! - **Memoria**: cada árbol reserva su cota antes de empezar y la ajusta al
//!   terminar; corren a la vez los que quepan.
//! - **Cancelable** en cada nodo.
//! - **Umbrales `f32`** redondeados hacia abajo: para variables `f32`,
//!   `x ≤ umbral` da lo mismo que con el punto medio exacto en `f64`.

use std::collections::BTreeMap;
use std::sync::Arc;

use florast_core::{CancelToken, ComputePool, FloRastError, MemoryBudget, Reservation, Result};
use futures::StreamExt;
use futures::stream::FuturesUnordered;
use ndarray::{Array2, ArrayView1};

use crate::sampling::SampleSet;
use crate::split::mix;

/// Marca de hoja en [`Forest::feature`].
const LEAF: u32 = u32::MAX;

/// Opciones de [`Forest::train`].
#[derive(Debug, Clone, PartialEq)]
pub struct ForestOptions {
    /// Número de árboles.
    pub trees: usize,
    /// Profundidad máxima; `None` = sin límite.
    pub max_depth: Option<usize>,
    /// Mínimo de píxeles distintos en cada hoja.
    pub min_leaf: usize,
    /// Peso de cada clase; `None` = todas 1.
    pub class_weights: Option<Vec<f32>>,
    /// Semilla.
    pub seed: u64,
}

/// Bosque entrenado. Los nodos de todos los árboles van seguidos; un hijo
/// siempre está después de su padre, así que recorrerlo siempre termina.
#[derive(Debug, Clone, PartialEq)]
pub struct Forest {
    pub(crate) features: usize,
    pub(crate) classes: usize,
    /// Primer nodo de cada árbol.
    pub(crate) roots: Vec<u32>,
    /// Variable que divide cada nodo, o [`LEAF`].
    pub(crate) feature: Vec<u32>,
    /// `x ≤ umbral` va a la izquierda.
    pub(crate) threshold: Vec<f32>,
    /// Hijo izquierdo; en una hoja, su fila en `probs`.
    pub(crate) left: Vec<u32>,
    /// Hijo derecho (0 en una hoja).
    pub(crate) right: Vec<u32>,
    /// Proporción de cada clase, por hoja.
    pub(crate) probs: Vec<f32>,
}

/// SplitMix64 como generador.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(1);
        mix(self.0)
    }

    /// Entero en `0..n`.
    fn below(&mut self, n: usize) -> usize {
        ((u128::from(self.next()) * n as u128) >> 64) as usize
    }
}

/// Punto medio de `a < b`, redondeado hacia abajo a `f32`: `a ≤ t < b`.
fn midpoint(a: f32, b: f32) -> f32 {
    let m = (f64::from(a) + f64::from(b)) / 2.0;
    let t = m as f32;
    let t = if f64::from(t) > m { t.next_down() } else { t };
    if t >= b || t < a { a } else { t }
}

/// División elegida para un nodo.
struct Cut {
    feature: usize,
    threshold: f32,
    /// `Σ izq² / izq + Σ der² / der`: crece cuando baja el Gini.
    score: f64,
}

/// Un árbol en construcción.
struct Builder<'a> {
    data: &'a SampleSet,
    o: &'a ForestOptions,
    classes: usize,
    tries: usize,
    rng: Rng,
    /// Peso de cada píxel (veces que salió × peso de su clase).
    weight: Vec<f64>,
    /// Píxeles del árbol; cada nodo es un tramo.
    rows: Vec<u32>,
    sorted: Vec<(f32, u32)>,
    order: Vec<usize>,
    tree: Forest,
    importance: Vec<f64>,
}

fn sum_squares(w: &[f64]) -> f64 {
    w.iter().map(|v| v * v).sum()
}

impl Builder<'_> {
    fn class(&self, row: u32) -> usize {
        self.data
            .y
            .get(row as usize)
            .copied()
            .map_or(0, usize::from)
    }

    fn weight(&self, row: u32) -> f64 {
        self.weight.get(row as usize).copied().unwrap_or(0.0)
    }

    fn totals(&self, a: usize, b: usize) -> Vec<f64> {
        let mut t = vec![0.0; self.classes];
        for &r in self.rows.iter().skip(a).take(b - a) {
            t[self.class(r)] += self.weight(r);
        }
        t
    }

    /// Mejor división del tramo `[a, b)`. Se miran `tries` variables al
    /// azar, y más si ninguna sirvió (p. ej. constantes en el nodo).
    fn best_cut(&mut self, a: usize, b: usize, totals: &[f64]) -> Option<Cut> {
        let p = self.order.len();
        let (n, min) = (b - a, self.o.min_leaf);
        let whole: f64 = totals.iter().sum();
        let mut best: Option<Cut> = None;
        for k in 0..p {
            if k >= self.tries && best.is_some() {
                break;
            }
            let j = k + self.rng.below(p - k);
            self.order.swap(k, j);
            let f = self.order[k];
            self.sorted.clear();
            let column = self.data.x.column(f);
            self.sorted.extend(
                self.rows
                    .iter()
                    .skip(a)
                    .take(n)
                    .map(|&r| (column[r as usize], r)),
            );
            self.sorted
                .sort_unstable_by(|x, y| x.0.total_cmp(&y.0).then(x.1.cmp(&y.1)));
            let mut left = vec![0.0; self.classes];
            let mut right = totals.to_vec();
            let mut left_sum = 0.0;
            for i in 1..n {
                let (value, row) = self.sorted[i - 1];
                let (c, w) = (self.class(row), self.weight(row));
                left[c] += w;
                right[c] -= w;
                left_sum += w;
                let next = self.sorted[i].0;
                if value >= next || i < min || n - i < min {
                    continue;
                }
                let right_sum = whole - left_sum;
                if left_sum <= 0.0 || right_sum <= 0.0 {
                    continue;
                }
                let score = sum_squares(&left) / left_sum + sum_squares(&right) / right_sum;
                if best.as_ref().is_none_or(|b| score > b.score) {
                    best = Some(Cut {
                        feature: f,
                        threshold: midpoint(value, next),
                        score,
                    });
                }
            }
        }
        best
    }

    /// Agrega un nodo sin terminar y devuelve su índice.
    fn push(&mut self) -> usize {
        self.tree.feature.push(LEAF);
        self.tree.threshold.push(0.0);
        self.tree.left.push(0);
        self.tree.right.push(0);
        self.tree.feature.len() - 1
    }

    fn grow(&mut self, cancel: &CancelToken) -> Result<()> {
        let root = self.push();
        // (nodo, tramo de `rows`, profundidad)
        let mut stack = vec![(root, 0usize, self.rows.len(), 0usize)];
        while let Some((node, a, b, depth)) = stack.pop() {
            cancel.check()?;
            let totals = self.totals(a, b);
            let whole: f64 = totals.iter().sum();
            let mixed = totals.iter().filter(|v| **v > 0.0).count() > 1;
            let room = b - a >= 2 * self.o.min_leaf.max(1);
            let deeper = self.o.max_depth.is_none_or(|m| depth < m);
            let cut = if mixed && room && deeper {
                self.best_cut(a, b, &totals)
            } else {
                None
            };
            let Some(cut) = cut else {
                self.tree.left[node] = (self.tree.probs.len() / self.classes) as u32;
                self.tree
                    .probs
                    .extend(totals.iter().map(|v| (v / whole) as f32));
                continue;
            };
            self.importance[cut.feature] += cut.score - sum_squares(&totals) / whole;
            let column = self.data.x.column(cut.feature);
            let mid = a + partition(&mut self.rows[a..b], |r| {
                column[r as usize] <= cut.threshold
            });
            let (l, r) = (self.push(), self.push());
            self.tree.feature[node] = cut.feature as u32;
            self.tree.threshold[node] = cut.threshold;
            self.tree.left[node] = l as u32;
            self.tree.right[node] = r as u32;
            stack.push((r, mid, b, depth + 1));
            stack.push((l, a, mid, depth + 1));
        }
        Ok(())
    }
}

/// Pone primero los que cumplen `f`; devuelve cuántos son.
fn partition(rows: &mut [u32], f: impl Fn(u32) -> bool) -> usize {
    let mut k = 0;
    for i in 0..rows.len() {
        if f(rows[i]) {
            rows.swap(i, k);
            k += 1;
        }
    }
    k
}

/// Un árbol terminado, con la memoria que ocupa.
struct Grown {
    tree: Forest,
    importance: Vec<f64>,
    _memory: Reservation,
}

/// Memoria por nodo: variable, umbral y dos hijos.
const NODE: usize = 16;

fn grow_tree(
    data: &SampleSet,
    o: &ForestOptions,
    classes: usize,
    index: usize,
    mut memory: Reservation,
    cancel: &CancelToken,
) -> Result<Grown> {
    let (n, p) = data.x.dim();
    let mut rng = Rng(mix(mix(o.seed) ^ index as u64));
    let mut weight = vec![0.0f64; n];
    for _ in 0..n {
        weight[rng.below(n)] += 1.0;
    }
    if let Some(cw) = &o.class_weights {
        for (w, y) in weight.iter_mut().zip(&data.y) {
            *w *= f64::from(cw.get(usize::from(*y)).copied().unwrap_or(1.0));
        }
    }
    let rows: Vec<u32> = (0..n as u32)
        .filter(|&i| weight[i as usize] > 0.0)
        .collect();
    let mut b = Builder {
        data,
        o,
        classes,
        tries: ((p as f64).sqrt() as usize).max(1),
        rng,
        sorted: Vec::with_capacity(rows.len()),
        rows,
        weight,
        order: (0..p).collect(),
        tree: Forest {
            features: p,
            classes,
            roots: vec![0],
            feature: Vec::new(),
            threshold: Vec::new(),
            left: Vec::new(),
            right: Vec::new(),
            probs: Vec::new(),
        },
        importance: vec![0.0; p],
    };
    b.grow(cancel)?;
    let (mut tree, mut importance) = (b.tree, b.importance);
    tree.feature.shrink_to_fit();
    tree.threshold.shrink_to_fit();
    tree.left.shrink_to_fit();
    tree.right.shrink_to_fit();
    tree.probs.shrink_to_fit();
    let total: f64 = importance.iter().sum();
    if total > 0.0 {
        importance.iter_mut().for_each(|v| *v /= total);
    }
    memory.shrink_to(tree.bytes());
    Ok(Grown {
        tree,
        importance,
        _memory: memory,
    })
}

/// Cota de la memoria de un árbol: el trabajo más el árbol más grande
/// posible (los vectores pueden crecer hasta el doble de lo que guardan).
fn tree_bound(n: usize, classes: usize, min_leaf: usize) -> u64 {
    let leaves = n / min_leaf.max(1) + 1;
    let work = n * (8 + 4 + 8);
    (work + 2 * (2 * leaves * NODE + leaves * classes * 4)) as u64
}

impl Forest {
    /// Entrena con `data`. `parallel` es cuántos árboles se construyen a la
    /// vez como máximo; no cambia el resultado. Devuelve también la
    /// importancia de cada variable (cuánto bajó el Gini, suma 1).
    ///
    /// `progress(hechos, total)` avisa los árboles terminados.
    #[allow(clippy::too_many_arguments)]
    pub async fn train(
        data: &Arc<SampleSet>,
        classes: usize,
        o: &ForestOptions,
        compute: &ComputePool,
        parallel: usize,
        budget: &Arc<MemoryBudget>,
        cancel: &CancelToken,
        progress: &dyn Fn(usize, usize),
    ) -> Result<(Self, Vec<f64>)> {
        let bad = |m: String| Err(FloRastError::InvalidInput(m));
        let (n, p) = data.x.dim();
        if o.trees == 0 || o.min_leaf == 0 || o.max_depth == Some(0) {
            return bad("`trees`, `min_leaf` y `max_depth` deben ser mayores que 0".into());
        }
        if n == 0 || p == 0 || data.y.iter().any(|y| usize::from(*y) >= classes) {
            return bad("no hay píxeles de entrenamiento válidos".into());
        }
        if let Some(w) = &o.class_weights
            && (w.len() != classes || w.iter().any(|v| !(v.is_finite() && *v > 0.0)))
        {
            return bad(format!(
                "`class_weights` necesita {classes} pesos mayores que 0, uno por clase"
            ));
        }
        let bound = tree_bound(n, classes, o.min_leaf);
        budget.check_fits(bound, "un árbol del bosque")?;

        let mut running = FuturesUnordered::new();
        let mut done: BTreeMap<usize, Grown> = BTreeMap::new();
        let mut failed: Option<FloRastError> = None;
        let mut next = 0;
        loop {
            while failed.is_none() && next < o.trees && running.len() < parallel.max(1) {
                let Some(memory) = budget.try_reserve(bound) else {
                    if running.is_empty() {
                        failed = Some(FloRastError::OutOfMemory {
                            needed: bound,
                            context: format!(
                                "el árbol {} de {}: use menos árboles, un `min_leaf` mayor o \
                                 más memoria",
                                next + 1,
                                o.trees
                            ),
                        });
                    }
                    break;
                };
                let (data, o, token) = (Arc::clone(data), o.clone(), cancel.clone());
                let index = next;
                running.push(async move {
                    let r = compute
                        .run(move || grow_tree(&data, &o, classes, index, memory, &token))
                        .await;
                    (index, r)
                });
                next += 1;
            }
            // Aunque uno falle se espera a los demás: así toda la memoria
            // queda devuelta al salir.
            let Some((index, r)) = running.next().await else {
                break;
            };
            match r {
                Ok(g) => {
                    done.insert(index, g);
                    progress(done.len(), o.trees);
                }
                Err(e) => failed = failed.or(Some(e)),
            }
        }
        if let Some(e) = failed {
            return Err(e);
        }

        let total: u64 = done.values().map(|g| g.tree.bytes()).sum();
        let _join = budget
            .try_reserve(total)
            .ok_or_else(|| FloRastError::OutOfMemory {
                needed: total,
                context: "unir los árboles del bosque: use menos árboles o un `min_leaf` mayor"
                    .into(),
            })?;
        let mut f = Self {
            features: p,
            classes,
            roots: Vec::with_capacity(o.trees),
            feature: Vec::new(),
            threshold: Vec::new(),
            left: Vec::new(),
            right: Vec::new(),
            probs: Vec::new(),
        };
        let count = |g: fn(&Forest) -> usize| done.values().map(|t| g(&t.tree)).sum::<usize>();
        let nodes = count(|t| t.feature.len());
        if nodes >= LEAF as usize {
            return bad(format!("el bosque tiene demasiados nodos ({nodes})"));
        }
        f.feature.reserve_exact(nodes);
        f.threshold.reserve_exact(nodes);
        f.left.reserve_exact(nodes);
        f.right.reserve_exact(nodes);
        f.probs.reserve_exact(count(|t| t.probs.len()));
        let mut importance = vec![0.0; p];
        for (_, g) in done {
            let t = g.tree;
            let base = f.feature.len() as u32;
            let leaf_base = (f.probs.len() / classes) as u32;
            f.roots.push(base);
            for ((k, l), r) in t.feature.iter().zip(&t.left).zip(&t.right) {
                let leaf = *k == LEAF;
                f.left.push(l + if leaf { leaf_base } else { base });
                f.right.push(if leaf { 0 } else { r + base });
            }
            f.feature.extend(t.feature);
            f.threshold.extend(t.threshold);
            f.probs.extend(t.probs);
            importance
                .iter_mut()
                .zip(&g.importance)
                .for_each(|(a, b)| *a += b / o.trees as f64);
        }
        Ok((f, importance))
    }

    /// Revisa un bosque que viene de un archivo: después de esto, ningún
    /// recorrido puede salirse ni quedar dando vueltas.
    pub fn check(&self) -> std::result::Result<(), String> {
        let n = self.feature.len();
        if self.features == 0 || self.classes < 2 || self.roots.is_empty() {
            return Err("bosque vacío".into());
        }
        if [self.threshold.len(), self.left.len(), self.right.len()] != [n; 3]
            || !self.probs.len().is_multiple_of(self.classes)
        {
            return Err("los tensores del bosque no tienen el mismo largo".into());
        }
        let leaves = self.probs.len() / self.classes;
        if self.roots.iter().any(|r| *r as usize >= n) {
            return Err("un árbol empieza fuera del bosque".into());
        }
        for i in 0..n {
            let (l, r) = (self.left[i] as usize, self.right[i] as usize);
            let ok = if self.feature[i] == LEAF {
                l < leaves
            } else {
                (self.feature[i] as usize) < self.features
                    && self.threshold[i].is_finite()
                    && (i + 1..n).contains(&l)
                    && (i + 1..n).contains(&r)
            };
            if !ok {
                return Err(format!("el nodo {i} del bosque no es válido"));
            }
        }
        if self.probs.iter().any(|p| !(0.0..=1.0).contains(p)) {
            return Err("una hoja tiene proporciones fuera de 0 a 1".into());
        }
        Ok(())
    }

    /// Memoria de los nodos y las hojas (bytes).
    pub fn bytes(&self) -> u64 {
        (self.feature.len() * NODE + (self.probs.len() + self.roots.len()) * 4) as u64
    }

    /// Número de árboles.
    pub fn trees(&self) -> usize {
        self.roots.len()
    }

    /// Número de nodos.
    pub fn nodes(&self) -> usize {
        self.feature.len()
    }

    /// Probabilidad de cada clase para un píxel, en `out` (una por clase).
    /// `x` trae todas las variables, finitas.
    pub fn predict(&self, x: ArrayView1<'_, f32>, out: &mut [f64]) {
        out.fill(0.0);
        for &root in &self.roots {
            let mut i = root as usize;
            while self.feature[i] != LEAF {
                let go_left = x[self.feature[i] as usize] <= self.threshold[i];
                i = if go_left { self.left[i] } else { self.right[i] } as usize;
            }
            let leaf = self.left[i] as usize * self.classes;
            for (o, p) in out.iter_mut().zip(self.probs.iter().skip(leaf)) {
                *o += f64::from(*p);
            }
        }
        let n = self.roots.len() as f64;
        out.iter_mut().for_each(|v| *v /= n);
    }

    /// Clase más probable de cada fila (empates → la menor).
    pub fn classify(&self, x: &Array2<f32>) -> Vec<u8> {
        let mut p = vec![0.0; self.classes];
        x.outer_iter()
            .map(|r| {
                self.predict(r, &mut p);
                argmax(&p) as u8
            })
            .collect()
    }
}

/// Posición del mayor (el primero, si hay empate).
pub(crate) fn argmax(p: &[f64]) -> usize {
    let mut best = 0;
    for (k, v) in p.iter().enumerate() {
        if *v > p[best] {
            best = k;
        }
    }
    best
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use futures::executor::block_on;

    /// Tres clases que ninguna variable separa sola; la cuarta es ruido.
    pub(crate) fn rings(n: usize, seed: u64, budget: &Arc<MemoryBudget>) -> SampleSet {
        let mut rng = Rng(seed);
        let mut unit = || (rng.next() >> 40) as f32 / (1u32 << 24) as f32;
        let x = Array2::from_shape_fn((n, 4), |_| 2.0 * unit() - 1.0);
        let y = x
            .outer_iter()
            .map(|r| match r[0] * r[0] + r[1] * r[1] {
                d if d < 0.3 => 0,
                d if d < 0.9 => 1,
                _ => 2,
            })
            .collect();
        SampleSet::from_parts(x, y, budget.try_reserve(0).unwrap())
    }

    fn opts() -> ForestOptions {
        ForestOptions {
            trees: 30,
            max_depth: None,
            min_leaf: 1,
            class_weights: None,
            seed: 11,
        }
    }

    fn fit(
        data: SampleSet,
        o: &ForestOptions,
        parallel: usize,
        budget: &Arc<MemoryBudget>,
    ) -> Result<(Forest, Vec<f64>)> {
        block_on(Forest::train(
            &Arc::new(data),
            3,
            o,
            &ComputePool::inline(),
            parallel,
            budget,
            &CancelToken::new(),
            &|_, _| {},
        ))
    }

    fn accuracy(f: &Forest, d: &SampleSet) -> f64 {
        let got = f.classify(&d.x);
        let hit = got.iter().zip(&d.y).filter(|(a, b)| a == b).count();
        hit as f64 / d.y.len() as f64
    }

    #[test]
    fn learns_what_no_single_feature_shows() {
        let b = MemoryBudget::new(64 << 20);
        let (f, importance) = fit(rings(1500, 1, &b), &opts(), 4, &b).unwrap();
        f.check().unwrap();
        assert_eq!(f.trees(), 30);
        let test = rings(1500, 2, &b);
        assert!(accuracy(&f, &test) > 0.92, "{}", accuracy(&f, &test));
        // Las dos variables que importan, muy por encima del ruido.
        assert!((importance.iter().sum::<f64>() - 1.0).abs() < 1e-9);
        assert!(importance[0].min(importance[1]) > 3.0 * importance[2].max(importance[3]));
        let mut p = [0.0; 3];
        for r in test.x.outer_iter().take(50) {
            f.predict(r, &mut p);
            assert!((p.iter().sum::<f64>() - 1.0).abs() < 1e-6);
        }
        assert_eq!(b.used(), 0);
    }

    #[test]
    fn same_forest_for_any_parallelism() {
        let b = MemoryBudget::new(64 << 20);
        let one = fit(rings(400, 1, &b), &opts(), 1, &b).unwrap();
        assert_eq!(one, fit(rings(400, 1, &b), &opts(), 7, &b).unwrap());
        // Con poca memoria corren menos a la vez, y sale lo mismo.
        let tight = MemoryBudget::new(3 * tree_bound(400, 3, 1) + one.0.bytes());
        assert_eq!(one, fit(rings(400, 1, &b), &opts(), 7, &tight).unwrap());
        assert_eq!(tight.used(), 0);
        let other = ForestOptions { seed: 12, ..opts() };
        assert_ne!(one.0, fit(rings(400, 1, &b), &other, 1, &b).unwrap().0);
    }

    #[test]
    fn limits_and_weights_are_respected() {
        let b = MemoryBudget::new(64 << 20);
        let o = ForestOptions {
            max_depth: Some(1),
            ..opts()
        };
        assert!(fit(rings(400, 1, &b), &o, 1, &b).unwrap().0.nodes() <= 3 * 30);
        let big = ForestOptions {
            min_leaf: 40,
            ..opts()
        };
        let (f, _) = fit(rings(400, 1, &b), &big, 1, &b).unwrap();
        // Unos 253 píxeles distintos por árbol: como mucho 6 hojas de 40.
        assert!(f.probs.len() / 3 <= 6 * 30 + 30, "{}", f.probs.len() / 3);
        // Una clase con mucho más peso se predice más.
        let times = |w| {
            let o = ForestOptions {
                class_weights: w,
                ..big.clone()
            };
            let (f, _) = fit(rings(400, 1, &b), &o, 1, &b).unwrap();
            let x = rings(400, 5, &b).x;
            f.classify(&x).iter().filter(|k| **k == 0).count()
        };
        assert!(times(Some(vec![20.0, 1.0, 1.0])) > times(None));
        for bad in [
            ForestOptions { trees: 0, ..opts() },
            ForestOptions {
                class_weights: Some(vec![1.0, 0.0, 1.0]),
                ..opts()
            },
        ] {
            assert!(fit(rings(50, 1, &b), &bad, 1, &b).is_err());
        }
    }

    #[test]
    fn no_memory_and_cancel_leave_nothing_behind() {
        let b = MemoryBudget::new(64 << 20);
        let small = MemoryBudget::new(1000);
        let r = fit(rings(400, 1, &b), &opts(), 2, &small);
        assert!(matches!(r, Err(FloRastError::OutOfMemory { .. })));
        assert_eq!(small.used(), 0);
        // Se cancela al terminar el tercer árbol.
        let cancel = CancelToken::new();
        let r = block_on(Forest::train(
            &Arc::new(rings(400, 1, &b)),
            3,
            &opts(),
            &ComputePool::inline(),
            2,
            &b,
            &cancel,
            &|done, _| {
                if done == 3 {
                    cancel.cancel();
                }
            },
        ));
        assert!(matches!(r, Err(FloRastError::Cancelled)));
        assert_eq!(b.used(), 0);
    }

    #[test]
    fn midpoints_never_reach_the_right_side() {
        for (a, b) in [
            (1.0f32, 1.0f32.next_up()),
            (-1.0f32.next_up(), -1.0),
            (0.1, 0.3),
            (f32::MIN, f32::MAX),
            (-0.0, f32::from_bits(1)),
        ] {
            let t = midpoint(a, b);
            assert!(a <= t && t < b, "{a} {t} {b}");
        }
    }

    #[test]
    fn broken_forests_are_rejected() {
        let b = MemoryBudget::new(64 << 20);
        let (f, _) = fit(rings(200, 1, &b), &opts(), 1, &b).unwrap();
        let broken = |change: fn(&mut Forest)| {
            let mut f = f.clone();
            change(&mut f);
            f.check().is_err()
        };
        assert!(broken(|f| f.left[0] = 0)); // ciclo
        assert!(broken(|f| f.right[0] = u32::MAX - 1));
        assert!(broken(|f| f.feature[0] = 4));
        assert!(broken(|f| f.threshold[0] = f32::NAN));
        assert!(broken(|f| f.roots[1] = u32::MAX));
        assert!(broken(|f| f.probs[0] = 1.5));
        assert!(broken(|f| {
            f.probs.pop();
        }));
        assert!(broken(|f| f.probs.truncate(3)));
    }
}
