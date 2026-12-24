use crate::context::Context;
use crate::metrics::{compute_net_demand, compute_tile_capacities};
use crate::placer::legalize::common::{verify_cluster_placement, verify_shared_mux_legality};
use crate::placer::legalize::sorted::sorted_legalize;
use crate::placer::type_aware::TypeAwarePlacement;
use crate::placer::PlacerError;

use super::state::{CongestionTarget, HeapState};

impl HeapState {
    pub(super) fn legalize(&mut self, ctx: &mut Context) -> Result<(), PlacerError> {
        let type_aware = TypeAwarePlacement::build(ctx, 0, 0);
        sorted_legalize(
            ctx,
            &self.movable_cells,
            &self.cell_x,
            &self.cell_y,
            &type_aware,
        )?;

        verify_cluster_placement(ctx)?;
        verify_shared_mux_legality(ctx)?;

        for (i, &cell_idx) in self.movable_cells.iter().enumerate() {
            if let Some(bel) = ctx.cell(cell_idx).bel() {
                let loc = bel.loc();
                self.cell_x[i] = f64::from(loc.x);
                self.cell_y[i] = f64::from(loc.y);
            }
        }

        Ok(())
    }

    /// Per movable cell, a target shifted away from over-capacity routing edges.
    pub(super) fn compute_congestion_targets(&self, ctx: &Context) -> Vec<CongestionTarget> {
        let n = self.movable_cells.len();
        let grid_w = self.grid_w;
        let grid_h = self.grid_h;
        let wu = grid_w as usize;
        let hu = grid_h as usize;
        let congestion_weight = self.cfg.congestion_weight;

        let (h_capacity, v_capacity) = compute_tile_capacities(ctx);

        let (h_demand, v_demand) = compute_net_demand(ctx);

        let max_x = f64::from(grid_w - 1);
        let max_y = f64::from(grid_h - 1);

        (0..n)
            .map(|i| {
                let cx = self.cell_x[i];
                let cy = self.cell_y[i];
                let ix = cx.round() as i32;
                let iy = cy.round() as i32;

                let east_congestion =
                    if ix >= 0 && (ix as usize) + 1 < wu && iy >= 0 && (iy as usize) < hu {
                        h_demand[iy as usize][ix as usize] / h_capacity[iy as usize][ix as usize]
                    } else {
                        0.0
                    };
                let west_congestion =
                    if ix > 0 && (ix as usize) < wu && iy >= 0 && (iy as usize) < hu {
                        h_demand[iy as usize][(ix - 1) as usize]
                            / h_capacity[iy as usize][(ix - 1) as usize]
                    } else {
                        0.0
                    };
                let south_congestion =
                    if iy >= 0 && (iy as usize) + 1 < hu && ix >= 0 && (ix as usize) < wu {
                        v_demand[iy as usize][ix as usize] / v_capacity[iy as usize][ix as usize]
                    } else {
                        0.0
                    };
                let north_congestion =
                    if iy > 0 && (iy as usize) < hu && ix >= 0 && (ix as usize) < wu {
                        v_demand[(iy - 1) as usize][ix as usize]
                            / v_capacity[(iy - 1) as usize][ix as usize]
                    } else {
                        0.0
                    };

                let dx = west_congestion - east_congestion;
                let dy = north_congestion - south_congestion;
                let max_congestion = east_congestion
                    .max(west_congestion)
                    .max(south_congestion)
                    .max(north_congestion);

                let over_capacity = max_congestion > 1.0;
                if over_capacity {
                    CongestionTarget {
                        x: (cx + dx).clamp(0.0, max_x),
                        y: (cy + dy).clamp(0.0, max_y),
                        weight: self.alpha * congestion_weight * (max_congestion - 1.0),
                    }
                } else {
                    CongestionTarget {
                        x: cx,
                        y: cy,
                        weight: 0.0,
                    }
                }
            })
            .collect()
    }
}
