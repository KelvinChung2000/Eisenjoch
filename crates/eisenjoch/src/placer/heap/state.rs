use crate::context::Context;
use crate::netlist::CellId;
use rustc_hash::FxHashMap;

use super::config::PlacerHeapCfg;
use super::spreading::SpreadModel;

pub struct HeapState {
    pub(super) cfg: PlacerHeapCfg,
    pub(super) movable_cells: Vec<CellId>,
    pub(super) cell_to_idx: FxHashMap<CellId, usize>,
    pub cell_x: Vec<f64>,
    pub cell_y: Vec<f64>,
    pub(super) legal_x: Vec<f64>,
    pub(super) legal_y: Vec<f64>,
    pub(super) cell_region: Vec<Option<u32>>,
    pub(super) alpha: f64,
    pub(super) grid_w: i32,
    pub(super) grid_h: i32,
    pub(super) congestion_targets: Option<Vec<CongestionTarget>>,
    pub(super) spread_model: SpreadModel,
}

pub(super) struct CongestionTarget {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) weight: f64,
}

impl HeapState {
    pub fn new(ctx: &Context, cfg: &PlacerHeapCfg) -> Self {
        let mut movable_cells = Vec::new();
        let mut cell_to_idx: FxHashMap<CellId, _> = FxHashMap::default();
        let mut cell_region = Vec::new();
        for (ci, cell) in ctx.design.iter_alive_cells() {
            if !cell.bel_strength.is_locked() {
                cell_to_idx.insert(ci, movable_cells.len());
                movable_cells.push(ci);
                cell_region.push(cell.region);
            }
        }

        let grid_w = ctx.chipdb().width();
        let grid_h = ctx.chipdb().height();
        let midpoint = |lo: i32, hi: i32| f64::midpoint(f64::from(lo), f64::from(hi));
        let (cell_x, cell_y): (Vec<f64>, Vec<f64>) = cell_region
            .iter()
            .map(|region| {
                region
                    .and_then(|index| ctx.design.region(index).bounding_box())
                    .map_or_else(
                        || (midpoint(0, grid_w - 1), midpoint(0, grid_h - 1)),
                        |bbox| (midpoint(bbox.x0, bbox.x1), midpoint(bbox.y0, bbox.y1)),
                    )
            })
            .unzip();

        Self {
            cfg: cfg.clone(),
            spread_model: SpreadModel::build(ctx, &movable_cells, &cell_to_idx),
            movable_cells,
            cell_to_idx,
            legal_x: cell_x.clone(),
            legal_y: cell_y.clone(),
            cell_x,
            cell_y,
            cell_region,
            alpha: cfg.alpha,
            grid_w,
            grid_h,
            congestion_targets: None,
        }
    }

    pub(super) fn continuous_hpwl(&self, ctx: &Context) -> f64 {
        let mut total = 0.0;
        for net_idx in ctx.design.iter_net_indices() {
            let net = ctx.net(net_idx);
            if !net.is_alive() || net.users().is_empty() {
                continue;
            }
            let Some(driver_pin) = net.driver_cell_port() else {
                continue;
            };
            let mut min_x = f64::MAX;
            let mut max_x = f64::MIN;
            let mut min_y = f64::MAX;
            let mut max_y = f64::MIN;
            let cells = std::iter::once(driver_pin.cell)
                .chain(net.users().iter().filter(|u| u.is_valid()).map(|u| u.cell));
            for cell_idx in cells {
                let (x, y) = if let Some(&i) = self.cell_to_idx.get(&cell_idx) {
                    (self.cell_x[i], self.cell_y[i])
                } else if let Some(loc) = ctx.cell_loc(cell_idx) {
                    (f64::from(loc.x), f64::from(loc.y))
                } else {
                    continue;
                };
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
            if min_x > max_x {
                continue;
            }
            total += (max_x - min_x) + (max_y - min_y);
        }
        total
    }

    pub(super) fn sync_positions_from_bels(&mut self, ctx: &Context) {
        for (idx, &cell_idx) in self.movable_cells.iter().enumerate() {
            if let Some(bel) = ctx.cell(cell_idx).bel() {
                let loc = bel.loc();
                self.cell_x[idx] = f64::from(loc.x);
                self.cell_y[idx] = f64::from(loc.y);
                self.legal_x[idx] = self.cell_x[idx];
                self.legal_y[idx] = self.cell_y[idx];
            }
        }
    }
}
