// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Red convolucional SPAN (variante SEN2SRLite) en Rust puro.
//!
//! Todas las convoluciones son «válidas» (sin relleno): cada una reduce el
//! mapa en un píxel por lado, así que un recorte ampliado en [`RADIUS`]
//! píxeles da el mismo resultado que la imagen completa. De ahí que no haya
//! costuras entre bloques ni haga falta mezclar traslapes.
//!
//! El cálculo pesado es un producto de matrices por fila (`matrixmultiply`,
//! Rust puro, con AVX2/FMA si el procesador los tiene).

use florast_core::{CancelToken, FloRastError, Result};
use ndarray::linalg::general_mat_mul;
use ndarray::{ArrayView2, ArrayViewMut2};

use crate::weights::Weights;

/// Píxeles que la red necesita por lado alrededor de lo que calcula.
pub const RADIUS: usize = 6;
/// Canales internos.
const F: usize = 24;
/// Lado máximo (píxeles de entrada) que se calcula de una vez. Acota la
/// memoria temporal sin importar el tamaño del bloque.
pub const TILE: usize = 96;

/// Mapa de características, con los datos en orden fila, canal, columna (los
/// canales de una fila quedan contiguos: forman una matriz `canales × ancho`).
#[derive(Debug, Clone, PartialEq)]
pub struct Map {
    /// Filas.
    pub h: usize,
    /// Canales.
    pub c: usize,
    /// Columnas.
    pub w: usize,
    /// Datos.
    pub data: Vec<f32>,
}

impl Map {
    /// Mapa de ceros.
    pub fn zeros(c: usize, h: usize, w: usize) -> Result<Self> {
        let n = c * h * w;
        let mut data = Vec::new();
        data.try_reserve_exact(n)
            .map_err(|_| FloRastError::OutOfMemory {
                needed: 4 * n as u64,
                context: format!("un mapa de la red de {c}×{h}×{w}"),
            })?;
        data.resize(n, 0.0);
        Ok(Self { h, c, w, data })
    }

    /// Canal `c` de la fila `r`.
    #[inline]
    pub fn row(&self, c: usize, r: usize) -> &[f32] {
        let at = (r * self.c + c) * self.w;
        &self.data[at..at + self.w]
    }

    /// Canal `c` de la fila `r`, modificable.
    #[inline]
    pub fn row_mut(&mut self, c: usize, r: usize) -> &mut [f32] {
        let at = (r * self.c + c) * self.w;
        &mut self.data[at..at + self.w]
    }

    /// Recorte de `h × w` desde `(r, c)`.
    pub fn crop(&self, r: usize, c: usize, h: usize, w: usize) -> Result<Self> {
        let mut o = Self::zeros(self.c, h, w)?;
        for y in 0..h {
            for k in 0..self.c {
                o.row_mut(k, y)
                    .copy_from_slice(&self.row(k, r + y)[c..c + w]);
            }
        }
        Ok(o)
    }
}

fn shape_err(e: ndarray::ShapeError) -> FloRastError {
    FloRastError::internal(format!("matriz de la red: {e}"))
}

/// `out = w · x + bias`, con `w` de `o × i` y `x` de `i × n`.
fn affine(w: &[f32], bias: &[f32], x: &[f32], out: &mut [f32], n: usize) -> Result<()> {
    let o = bias.len();
    let i = w.len() / o;
    for (row, b) in out.chunks_exact_mut(n).zip(bias) {
        row.fill(*b);
    }
    general_mat_mul(
        1.0,
        &ArrayView2::from_shape((o, i), w).map_err(shape_err)?,
        &ArrayView2::from_shape((i, n), x).map_err(shape_err)?,
        1.0,
        &mut ArrayViewMut2::from_shape((o, n), out).map_err(shape_err)?,
    );
    Ok(())
}

/// Convolución 3×3 sin relleno.
struct Conv3 {
    ci: usize,
    /// `salidas × (9 · entradas)`: por cada posición de la ventana (fila por
    /// fila), todos los canales de entrada.
    w: Vec<f32>,
    bias: Vec<f32>,
}

impl Conv3 {
    /// `src` en el orden del archivo: salida, entrada, fila, columna.
    fn new(src: &[f32], bias: Vec<f32>, ci: usize) -> Self {
        let mut w = vec![0.0; src.len()];
        for (o, (dst, src)) in w
            .chunks_exact_mut(9 * ci)
            .zip(src.chunks_exact(9 * ci))
            .enumerate()
        {
            debug_assert!(o < bias.len());
            for i in 0..ci {
                for t in 0..9 {
                    dst[t * ci + i] = src[i * 9 + t];
                }
            }
        }
        Self { ci, w, bias }
    }

    fn load(ws: &mut Weights, name: &str, ci: usize, co: usize) -> Result<Self> {
        let src = ws.take(&format!("{name}.weight"), &[co, ci, 3, 3])?;
        let bias = ws.take(&format!("{name}.bias"), &[co])?;
        Ok(Self::new(&src, bias, ci))
    }

    fn apply(&self, x: &Map, cancel: &CancelToken) -> Result<Map> {
        if x.c != self.ci || x.h < 3 || x.w < 3 {
            return Err(FloRastError::internal(format!(
                "convolución de {} canales sobre {}×{}×{}",
                self.ci, x.c, x.h, x.w
            )));
        }
        let (h, w, co) = (x.h - 2, x.w - 2, self.bias.len());
        let mut out = Map::zeros(co, h, w)?;
        let mut patch = vec![0.0f32; 9 * self.ci * w];
        for (r, dst) in out.data.chunks_exact_mut(co * w).enumerate() {
            if r % 16 == 0 {
                cancel.check()?;
            }
            for (k, p) in patch.chunks_exact_mut(w).enumerate() {
                let (t, c) = (k / self.ci, k % self.ci);
                p.copy_from_slice(&x.row(c, r + t / 3)[t % 3..t % 3 + w]);
            }
            affine(&self.w, &self.bias, &patch, dst, w)?;
        }
        Ok(out)
    }
}

/// Bloque de atención sin parámetros de SPAN.
struct Block {
    c1: Conv3,
    c2: Conv3,
    c3: Conv3,
}

fn silu(m: &mut Map) {
    for v in &mut m.data {
        *v /= 1.0 + (-*v).exp();
    }
}

impl Block {
    fn load(ws: &mut Weights, name: &str) -> Result<Self> {
        let mut c = |k: &str| Conv3::load(ws, &format!("{name}.{k}"), F, F);
        Ok(Self {
            c1: c("c1")?,
            c2: c("c2")?,
            c3: c("c3")?,
        })
    }

    /// Salida del bloque (3 píxeles menos por lado) y activación de su
    /// primera convolución (1 menos por lado).
    fn apply(&self, x: &Map, cancel: &CancelToken) -> Result<(Map, Map)> {
        let mut a1 = self.c1.apply(x, cancel)?;
        silu(&mut a1);
        let mut a2 = self.c2.apply(&a1, cancel)?;
        silu(&mut a2);
        let mut o = self.c3.apply(&a2, cancel)?;
        for r in 0..o.h {
            for c in 0..F {
                let skip = &x.row(c, r + 3)[3..];
                for (v, s) in o.row_mut(c, r).iter_mut().zip(skip) {
                    let att = 1.0 / (1.0 + (-*v).exp()) - 0.5;
                    *v = (*v + s) * att;
                }
            }
        }
        Ok((o, a1))
    }
}

/// Red completa: `inputs` bandas → `outputs` bandas `scale` veces más finas.
pub struct Net {
    inputs: usize,
    outputs: usize,
    scale: usize,
    conv1: Conv3,
    first: Block,
    last: Block,
    conv2: Conv3,
    cat_w: Vec<f32>,
    cat_b: Vec<f32>,
    up: Conv3,
}

impl std::fmt::Debug for Net {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Net({} → {} bandas, ×{})",
            self.inputs, self.outputs, self.scale
        )
    }
}

impl Net {
    fn load(bytes: &[u8], inputs: usize, outputs: usize, scale: usize) -> Result<Self> {
        let mut ws = Weights::parse(bytes)?;
        Ok(Self {
            inputs,
            outputs,
            scale,
            conv1: Conv3::load(&mut ws, "conv_1", inputs, F)?,
            first: Block::load(&mut ws, "first")?,
            last: Block::load(&mut ws, "last")?,
            conv2: Conv3::load(&mut ws, "conv_2", F, F)?,
            cat_w: ws.take("conv_cat.weight", &[F, 4 * F, 1, 1])?,
            cat_b: ws.take("conv_cat.bias", &[F])?,
            up: Conv3::load(&mut ws, "up", F, outputs * scale * scale)?,
        })
    }

    /// Rojo, verde, azul e infrarrojo cercano de 10 m → 2,5 m.
    pub fn rgbn_x4() -> Result<Self> {
        let w = include_bytes!("../models/sen2srlite_rgbn_x4.safetensors");
        Self::load(w, 4, 4, 4)
    }

    /// Rojo, verde, azul e infrarrojo cercano de 10 m → 5 m.
    pub fn rgbn_x2() -> Result<Self> {
        let w = include_bytes!("../models/florast_rgbn_x2.safetensors");
        Self::load(w, 4, 4, 2)
    }

    /// B05, B06, B07, B8A, B11 y B12 (interpoladas a 10 m) más B02, B03, B04
    /// y B08 → las seis primeras a 10 m.
    pub fn rswir_x2() -> Result<Self> {
        let w = include_bytes!("../models/florast_rswir_x2.safetensors");
        Self::load(w, 10, 6, 1)
    }

    /// Las mismas entradas que [`Net::rswir_x2`] → las seis primeras a 5 m.
    pub fn rswir_x4() -> Result<Self> {
        let w = include_bytes!("../models/florast_rswir_x4.safetensors");
        Self::load(w, 10, 6, 2)
    }

    /// Bandas de entrada.
    pub fn inputs(&self) -> usize {
        self.inputs
    }

    /// Bandas de salida.
    pub fn outputs(&self) -> usize {
        self.outputs
    }

    /// Cuántas veces más fina es la salida.
    pub fn scale(&self) -> usize {
        self.scale
    }

    /// Cota de la memoria temporal de [`Net::run`], sin entrada ni salida.
    pub fn scratch_bytes(&self) -> u64 {
        let side = (TILE + 2 * RADIUS) as u64;
        let channels = self.inputs + 8 * F + 2 * self.up.bias.len();
        // Más los buffers de `matrixmultiply` y la ventana de una fila.
        4 * side * side * channels as u64 + (2 << 20)
    }

    /// Calcula la salida de `x`: `scale · (alto − 2·RADIUS)` filas y lo
    /// mismo en columnas, sin valores negativos.
    pub fn run(&self, x: &Map, cancel: &CancelToken) -> Result<Map> {
        if x.c != self.inputs || x.h <= 2 * RADIUS || x.w <= 2 * RADIUS {
            return Err(FloRastError::internal(format!(
                "entrada de {}×{}×{} para {self:?}",
                x.c, x.h, x.w
            )));
        }
        let (h, w, s) = (x.h - 2 * RADIUS, x.w - 2 * RADIUS, self.scale);
        let mut out = Map::zeros(self.outputs, h * s, w * s)?;
        for r0 in (0..h).step_by(TILE) {
            for c0 in (0..w).step_by(TILE) {
                let (th, tw) = (TILE.min(h - r0), TILE.min(w - c0));
                let sub = x.crop(r0, c0, th + 2 * RADIUS, tw + 2 * RADIUS)?;
                let y = self.features(sub, cancel)?;
                // Reordena los canales en subpíxeles.
                for r in 0..th * s {
                    for b in 0..self.outputs {
                        let dst = &mut out.row_mut(b, r0 * s + r)[c0 * s..(c0 + tw) * s];
                        for j in 0..s {
                            let src = y.row((b * s + r % s) * s + j, r / s);
                            for (d, v) in dst[j..].iter_mut().step_by(s).zip(src) {
                                *d = v.max(0.0);
                            }
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    /// Salida antes de reordenar los canales en subpíxeles.
    fn features(&self, x: Map, cancel: &CancelToken) -> Result<Map> {
        let f = self.conv1.apply(&x, cancel)?;
        drop(x);
        let (b1, _) = self.first.apply(&f, cancel)?;
        let (b6, a6) = self.last.apply(&f, cancel)?;
        let n = self.conv2.apply(&b6, cancel)?;
        drop(b6);
        // Une las cuatro ramas, recortadas al mismo centro.
        let mut cat = Map::zeros(F, n.h, n.w)?;
        let mut rows = vec![0.0f32; 4 * F * n.w];
        for (r, dst) in cat.data.chunks_exact_mut(F * n.w).enumerate() {
            for (k, d) in rows.chunks_exact_mut(n.w).enumerate() {
                let (m, cut) = match k / F {
                    0 => (&f, 4),
                    1 => (&n, 0),
                    2 => (&b1, 1),
                    _ => (&a6, 3),
                };
                d.copy_from_slice(&m.row(k % F, r + cut)[cut..cut + n.w]);
            }
            affine(&self.cat_w, &self.cat_b, &rows, dst, n.w)?;
        }
        drop((f, b1, a6, n));
        self.up.apply(&cat, cancel)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn noise(c: usize, h: usize, w: usize) -> Map {
        let mut m = Map::zeros(c, h, w).unwrap();
        let mut s = 88172645463325252u64;
        for v in &mut m.data {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            *v = (s % 4000) as f32 / 10_000.0;
        }
        m
    }

    /// La convolución por matrices da lo mismo que la definición.
    #[test]
    fn conv_matches_definition() {
        let (ci, co) = (3, 2);
        let x = noise(ci, 7, 9);
        let k = noise(1, 1, co * ci * 9).data;
        let bias = vec![0.5, -0.25];
        let y = Conv3::new(&k, bias.clone(), ci)
            .apply(&x, &CancelToken::new())
            .unwrap();
        assert_eq!((y.c, y.h, y.w), (co, 5, 7));
        for o in 0..co {
            for r in 0..5 {
                for c in 0..7 {
                    let mut e = bias[o];
                    for i in 0..ci {
                        for t in 0..9 {
                            e += k[(o * ci + i) * 9 + t] * x.row(i, r + t / 3)[c + t % 3];
                        }
                    }
                    assert!((y.row(o, r)[c] - e).abs() < 1e-5);
                }
            }
        }
    }

    /// El resultado no depende de cómo se parte la imagen.
    #[test]
    fn crops_match_the_whole() {
        for net in [
            Net::rgbn_x4().unwrap(),
            Net::rgbn_x2().unwrap(),
            Net::rswir_x2().unwrap(),
            Net::rswir_x4().unwrap(),
        ] {
            let x = noise(net.inputs(), 130, 141);
            let t = CancelToken::new();
            let whole = net.run(&x, &t).unwrap();
            let (r, c, h, w) = (17, 33, 40, 29);
            let sub = x.crop(r, c, h + 2 * RADIUS, w + 2 * RADIUS).unwrap();
            let part = net.run(&sub, &t).unwrap();
            let s = net.scale();
            let same = whole.crop(r * s, c * s, h * s, w * s).unwrap();
            for (a, b) in part.data.iter().zip(&same.data) {
                assert!((a - b).abs() < 1e-5, "{a} {b}");
            }
        }
    }

    #[test]
    fn cancels() {
        let t = CancelToken::new();
        t.cancel();
        let net = Net::rgbn_x4().unwrap();
        assert!(net.run(&noise(4, 64, 64), &t).unwrap_err().is_cancelled());
    }

    #[test]
    fn corrupt_weights_are_errors() {
        let good = include_bytes!("../models/sen2srlite_rgbn_x4.safetensors");
        for bytes in [&good[..0], &good[..100], &good[..good.len() - 4]] {
            assert!(Net::load(bytes, 4, 4, 4).is_err());
        }
        assert!(Net::load(good, 10, 6, 1).is_err());
    }
}
