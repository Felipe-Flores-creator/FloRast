// SPDX-FileCopyrightText: 2026 Felipe Flores Cuadra
// SPDX-License-Identifier: MIT

//! Plan de un dataset: qué chips hay y a qué división va cada uno, sin leer
//! un solo píxel. El plan ocupa unos pocos bytes por chip; los píxeles se
//! leen después, de a un chip, con [`crate::read_chip`].

use florast_core::{Result, Window};

use crate::grid::ChipGrid;
use crate::labels::Labels;
use crate::split::{SpatialSplit, Split};

/// Un chip del plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChipRef {
    /// Índice del chip en la grilla (estable: sirve de semilla de aumentos).
    pub index: usize,
    /// Ventana en el ráster.
    pub window: Window,
    /// División.
    pub split: Split,
    /// `true` si algún polígono etiquetado toca el chip.
    pub labeled: bool,
}

/// Opciones del plan.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DatasetOptions {
    /// Fracción (0 a 1) de chips **sin** etiquetas que se conservan, para que
    /// el modelo también vea fondo. Se eligen de forma determinista.
    pub keep_unlabeled: f64,
    /// Semilla para elegir los chips sin etiquetas.
    pub seed: u64,
}

impl Default for DatasetOptions {
    fn default() -> Self {
        Self {
            keep_unlabeled: 0.1,
            seed: 0,
        }
    }
}

/// Lista los chips de `grid` con su división. Se descartan los que cruzan
/// un borde entre bloques de la división y, según `opts`, parte de los que no
/// tienen etiquetas.
pub fn plan_dataset(
    grid: &ChipGrid,
    labels: &Labels,
    split: &SpatialSplit,
    opts: DatasetOptions,
) -> Result<Vec<ChipRef>> {
    if !(0.0..=1.0).contains(&opts.keep_unlabeled) {
        return Err(florast_core::FloRastError::InvalidInput(format!(
            "keep_unlabeled debe estar entre 0 y 1 (es {})",
            opts.keep_unlabeled
        )));
    }
    let mut out = Vec::new();
    for (index, window) in grid.windows().enumerate() {
        let Some(sp) = split.assign(window) else {
            continue;
        };
        let labeled = labels.touches(window);
        if !labeled {
            let u = crate::split::unit(crate::split::mix(opts.seed ^ index as u64));
            if u >= opts.keep_unlabeled {
                continue;
            }
        }
        out.push(ChipRef {
            index,
            window,
            split: sp,
            labeled,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::{D4, chip_bytes, read_chip};
    use florast_core::{
        Affine, BlockData, BlockSource, CancelToken, ComputePool, Crs, DType, Fetched,
        MemoryBudget, RasterSpec, ReadCost, ReadPlan, Reservation, SourceCtx, TileCache,
    };
    use florast_vector::Layer;
    use futures::future::BoxFuture;
    use ndarray::Array3;

    /// Ráster sintético de 3 bandas: valor = banda·1000 + fila·W + columna
    /// (módulo 1000); 0 es nodata.
    struct Synth(RasterSpec);
    struct Plan(Window, usize);
    struct Done(Window, usize);

    impl BlockSource for Synth {
        fn spec(&self) -> &RasterSpec {
            &self.0
        }
        fn plan(&self, w: Window, _: &SourceCtx<'_>) -> Result<Box<dyn ReadPlan>> {
            Ok(Box::new(Plan(w, self.0.width)))
        }
    }
    impl ReadPlan for Plan {
        fn cost(&self) -> ReadCost {
            ReadCost {
                load: 1024,
                decoded: (self.0.pixels() * 3 * 2) as u64,
            }
        }
        fn start(self: Box<Self>, _: Reservation) -> BoxFuture<'static, Result<Box<dyn Fetched>>> {
            Box::pin(async move { Ok(Box::new(Done(self.0, self.1)) as Box<dyn Fetched>) })
        }
    }
    impl Fetched for Done {
        fn decode(self: Box<Self>, _: &CancelToken) -> Result<BlockData> {
            let (w, width) = (self.0, self.1);
            Ok(BlockData::U16(Array3::from_shape_fn(
                (3, w.height, w.width),
                |(b, r, c)| (b * 1000 + ((w.row + r) * width + w.col + c) % 1000) as u16,
            )))
        }
    }

    fn spec() -> RasterSpec {
        let mut s = RasterSpec::new(
            64,
            64,
            3,
            DType::U16,
            Affine::north_up(0.0, 64.0, 1.0, 1.0),
            Crs::Epsg(32719),
        )
        .unwrap();
        s.nodata = Some(0.0);
        s
    }

    fn labels() -> Labels {
        // Un árbol en columnas 4..10, filas 4..10.
        let l = Layer::parse(
            r#"{"type":"FeatureCollection","crs":{"type":"name","properties":{"name":"EPSG:32719"}},
            "features":[{"type":"Feature","properties":{},"geometry":{"type":"Polygon",
            "coordinates":[[[4,54],[10,54],[10,60],[4,60],[4,54]]]}}]}"#,
        )
        .unwrap();
        Labels::new(&l, &spec(), None, None).unwrap()
    }

    #[test]
    fn plan_is_deterministic_and_keeps_labeled_chips() {
        let g = ChipGrid::new(64, 64, 16, 8).unwrap();
        let s = SpatialSplit::new(32, 0.5, 0.25, 3).unwrap();
        let lab = labels();
        let all = DatasetOptions {
            keep_unlabeled: 1.0,
            seed: 1,
        };
        let none = DatasetOptions {
            keep_unlabeled: 0.0,
            ..all
        };
        let a = plan_dataset(&g, &lab, &s, all).unwrap();
        assert_eq!(a, plan_dataset(&g, &lab, &s, all).unwrap());
        // 7×7 chips; por eje quedan los 3 de cada bloque de 32 px (inicios
        // 0, 8, 16 y 32, 40, 48) → 6×6 = 36.
        assert_eq!(a.len(), 36);
        let only = plan_dataset(&g, &lab, &s, none).unwrap();
        assert!(only.iter().all(|c| c.labeled));
        assert_eq!(only.len(), a.iter().filter(|c| c.labeled).count());
        assert!(!only.is_empty());
    }

    #[test]
    fn chip_read_is_budgeted_and_augmentable() {
        let budget = MemoryBudget::new(64 * 1024);
        let cache = TileCache::new(&budget, 0);
        let compute = ComputePool::inline();
        let ctx = SourceCtx {
            cache: &cache,
            compute: &compute,
            budget: &budget,
        };
        let src = Synth(spec());
        let w = Window::new(16, 8, 16, 16);
        let cancel = CancelToken::new();
        let chip = futures::executor::block_on(read_chip(&src, w, &ctx, &cancel)).unwrap();
        assert_eq!(chip.image.dim(), (3, 16, 16));
        assert_eq!(chip.image[[1, 0, 0]], (1000 + 8 * 64 + 16) as f32);
        // Mientras vive el chip su imagen sigue reservada; el pico no pasa de
        // imagen + carga + bloque decodificado.
        assert_eq!(budget.used(), 3 * 256 * 4);
        assert!(budget.peak() <= 3 * 256 * 4 + 1024 + 3 * 256 * 2);
        assert!(chip_bytes(3, 16) >= budget.used());
        drop(chip);
        assert_eq!(budget.used(), 0);

        // El píxel (0, 0) de la banda 0 vale 0 = nodata: NaN con nodata, 0
        // si se pide ignorarlo (para fotos donde el nodata es un color válido).
        let w0 = Window::new(0, 0, 2, 2);
        let a = futures::executor::block_on(read_chip(&src, w0, &ctx, &cancel)).unwrap();
        assert!(a.image[[0, 0, 0]].is_nan());
        let b = futures::executor::block_on(crate::read_chip_with(&src, w0, &ctx, &cancel, false))
            .unwrap();
        assert_eq!(b.image[[0, 0, 0]], 0.0);
        assert_eq!(b.image[[0, 0, 1]], 1.0);
        drop((a, b));

        // Nodata → NaN (el píxel (0, 0) de la banda 0 vale 0).
        let c0 =
            futures::executor::block_on(read_chip(&src, Window::new(0, 0, 16, 16), &ctx, &cancel))
                .unwrap();
        assert!(c0.image[[0, 0, 0]].is_nan());
        drop(c0);

        // Un chip que no cabe falla antes de leer.
        let big =
            futures::executor::block_on(read_chip(&src, Window::new(0, 0, 64, 64), &ctx, &cancel));
        assert!(matches!(
            big,
            Err(florast_core::FloRastError::OutOfMemory { .. })
        ));
        assert_eq!(budget.used(), 0);

        // Cancelado antes de empezar.
        let cancelled = CancelToken::new();
        cancelled.cancel();
        assert!(futures::executor::block_on(read_chip(&src, w, &ctx, &cancelled)).is_err());

        // Imagen, máscara y cajas giran juntas.
        let lab = labels();
        let w = Window::new(0, 0, 16, 16);
        let d = D4 { rot: 1, flip: true };
        let mask = d.apply2(lab.mask(w).view()).unwrap();
        let boxes = d.apply_boxes(16, &lab.boxes(w, 1.0));
        assert_eq!(boxes.len(), 1);
        let b = boxes[0];
        let inside = mask.indexed_iter().filter(|(_, v)| **v == 1).count();
        assert_eq!(inside as f32, (b.x1 - b.x0) * (b.y1 - b.y0));
        assert_eq!(mask[[b.y0 as usize, b.x0 as usize]], 1);
    }
}
