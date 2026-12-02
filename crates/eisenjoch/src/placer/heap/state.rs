use crate::context::Context;
use crate::netlist::CellId;
use rustc_hash::FxHashMap;

use super::config::PlacerHeapCfg;
use super::spreading::SpreadModel;
use crate::placer::PlacerError;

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
    pub fn new(ctx: &Context, cfg: &PlacerHeapCfg) -> Result<Self, PlacerError> {
        let mut movable_cells = Vec::new();
        let mut cell_to_idx = FxHashMap::default();
        let mut cell_region = Vec::new();

        for (ci, cell) in ctx.design.iter_alive_cells() {
            if !cell.bel_strength.is_locked() {
                let idx = movable_cells.len();
                cell_to_idx.insert(ci, idx);
                movable_cells.push(ci);
                cell_region.push(cell.region);
            }
        }

        let n = movable_cells.len();
        let grid_w = ctx.chipdb().width();
        let grid_h = ctx.chipdb().height();

        let cx = (grid_w as f64 - 1.0) / 2.0;
        let cy = (grid_h as f64 - 1.0) / 2.0;
        let mut cell_x = vec![cx; n];
        let mut cell_y = vec![cy; n];

        for i in 0..n {
            if let Some(region_idx) = cell_region[i] {
                if let Some(bbox) = ctx.design.region(region_idx).bounding_box() {
                    cell_x[i] = (bbox.x0 as f64 + bbox.x1 as f64) / 2.0;
                    cell_y[i] = (bbox.y0 as f64 + bbox.y1 as f64) / 2.0;
                }
            }
        }

        let spread_model = SpreadModel::build(ctx, &movable_cells, &cell_to_idx);

        Ok(Self {
            cfg: cfg.clone(),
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
            spread_model,
        })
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
                let (x, y) = match self.cell_to_idx.get(&cell_idx) {
                    Some(&i) => (self.cell_x[i], self.cell_y[i]),
                    None => match ctx.cell(cell_idx).bel() {
                        Some(bel) => {
                            let loc = bel.loc();
                            (loc.x as f64, loc.y as f64)
                        }
                        None => continue,
                    },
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
            let cell = ctx.cell(cell_idx);
            if let Some(bel) = cell.bel() {
                let loc = bel.loc();
                self.cell_x[idx] = loc.x as f64;
                self.cell_y[idx] = loc.y as f64;
                self.legal_x[idx] = loc.x as f64;
                self.legal_y[idx] = loc.y as f64;
            }
        }
    }
}
