use crate::context::Context;
use crate::metrics::{compute_net_demand, compute_tile_capacities};
use crate::placer::legalize::{self, LegalizerKind};
use crate::placer::PlacerError;

use super::state::{CongestionTarget, HeapState};

/// Demand over capacity of the routing edge that leaves tile `(x, y)`; 0.0 for an
/// edge outside the `(columns, rows)` edge grid.
fn edge_usage(
    demand: &[Vec<f64>],
    capacity: &[Vec<f64>],
    (x, y): (i32, i32),
    (columns, rows): (i32, i32),
) -> f64 {
    if !(0..columns).contains(&x) || !(0..rows).contains(&y) {
        return 0.0;
    }
    demand[y as usize][x as usize] / capacity[y as usize][x as usize]
}

impl HeapState {
    pub(super) fn legalize(&mut self, ctx: &mut Context) -> Result<(), PlacerError> {
        legalize::legalize(
            ctx,
            &self.movable_cells,
            &self.cell_x,
            &self.cell_y,
            LegalizerKind::Sorted,
        )?;
        self.sync_positions_from_bels(ctx);
        Ok(())
    }

    /// Per movable cell, a target shifted away from over-capacity routing edges.
    pub(super) fn compute_congestion_targets(&self, ctx: &Context) -> Vec<CongestionTarget> {
        let (h_capacity, v_capacity) = compute_tile_capacities(ctx);
        let (h_demand, v_demand) = compute_net_demand(ctx);
        let (width, height) = (self.grid_w, self.grid_h);
        let h_usage = |tile| edge_usage(&h_demand, &h_capacity, tile, (width - 1, height));
        let v_usage = |tile| edge_usage(&v_demand, &v_capacity, tile, (width, height - 1));

        self.cell_x
            .iter()
            .zip(&self.cell_y)
            .map(|(&cx, &cy)| {
                let (x, y) = (cx.round() as i32, cy.round() as i32);
                let (east, west) = (h_usage((x, y)), h_usage((x - 1, y)));
                let (south, north) = (v_usage((x, y)), v_usage((x, y - 1)));
                let max_usage = east.max(west).max(south).max(north);
                if max_usage > 1.0 {
                    CongestionTarget {
                        x: (cx + (west - east)).clamp(0.0, f64::from(width - 1)),
                        y: (cy + (north - south)).clamp(0.0, f64::from(height - 1)),
                        weight: self.alpha * self.cfg.congestion_weight * (max_usage - 1.0),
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
