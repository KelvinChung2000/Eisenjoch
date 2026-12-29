//! Congestion cache for incremental demand tracking during SA.

use crate::context::Context;
use crate::metrics::compute_tile_capacities;
use crate::metrics::congestion::bresenham_line_into;
use crate::netlist::NetId;
use rustc_hash::FxHashSet;

/// Per-edge routing demand, updated incrementally as nets move; only
/// over-capacity edges add cost. Both updates trace a net from its cells' current
/// positions, so remove a net before any of its cells moves.
pub struct CongestionCache {
    east_demand: Vec<Vec<f64>>,
    south_demand: Vec<Vec<f64>>,
    east_capacity: Vec<Vec<f64>>,
    south_capacity: Vec<Vec<f64>>,
    applied: FxHashSet<NetId>,
    points: Vec<(i32, i32)>,
    /// Sum over edges of `max(0, demand / capacity - 1)`.
    cached_cost: f64,
}

impl CongestionCache {
    pub fn new(ctx: &Context) -> Self {
        let width = ctx.chipdb().width() as usize;
        let height = ctx.chipdb().height() as usize;
        let (east_capacity, south_capacity) = compute_tile_capacities(ctx);
        let mut cache = Self {
            east_demand: vec![vec![0.0; width]; height],
            south_demand: vec![vec![0.0; width]; height],
            east_capacity,
            south_capacity,
            applied: FxHashSet::default(),
            points: Vec::new(),
            cached_cost: 0.0,
        };
        let nets: Vec<NetId> = ctx.design.iter_alive_nets().map(|(net, _)| net).collect();
        cache.add_nets(ctx, &nets);
        cache
    }

    pub fn total_congestion_cost(&self) -> f64 {
        self.cached_cost
    }

    pub(super) fn add_nets(&mut self, ctx: &Context, nets: &[NetId]) {
        for &net in nets {
            if self.trace_net(ctx, net, 1.0) {
                self.applied.insert(net);
            }
        }
    }

    /// Skips a net that is not applied.
    pub(super) fn remove_nets(&mut self, ctx: &Context, nets: &[NetId]) {
        for net in nets {
            if self.applied.remove(net) {
                self.trace_net(ctx, *net, -1.0);
            }
        }
    }

    /// Adds `demand` along the net's driver-to-sink lines. False when it has no placed driver.
    fn trace_net(&mut self, ctx: &Context, net: NetId, demand: f64) -> bool {
        let net = ctx.design.net(net);
        let Some(driver) = net.driver().and_then(|pin| ctx.cell_loc(pin.cell)) else {
            return false;
        };
        for user in net.users().iter().filter(|user| user.is_valid()) {
            if let Some(sink) = ctx.cell_loc(user.cell) {
                bresenham_line_into(&mut self.points, driver.x, driver.y, sink.x, sink.y);
                self.apply_crossings(demand);
            }
        }
        true
    }

    fn apply_crossings(&mut self, demand: f64) {
        for i in 1..self.points.len() {
            let ((x1, y1), (x2, y2)) = (self.points[i - 1], self.points[i]);
            if x1 != x2 {
                self.cached_cost += penalty_change(
                    &mut self.east_demand[y1 as usize][x1.min(x2) as usize],
                    self.east_capacity[y1 as usize][x1.min(x2) as usize],
                    demand,
                );
            }
            if y1 != y2 {
                self.cached_cost += penalty_change(
                    &mut self.south_demand[y1.min(y2) as usize][x1 as usize],
                    self.south_capacity[y1.min(y2) as usize][x1 as usize],
                    demand,
                );
            }
        }
    }
}

/// Applies `change` to one edge and returns how much its over-capacity penalty rises.
#[inline]
fn penalty_change(demand: &mut f64, capacity: f64, change: f64) -> f64 {
    let penalty = |demand: f64| (demand / capacity - 1.0).max(0.0);
    let before = penalty(*demand);
    *demand = (*demand + change).max(0.0);
    penalty(*demand) - before
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chipdb::Loc;
    use crate::common::PlaceStrength;
    use crate::context::example_context;
    use crate::netlist::PortType;

    /// What the cache keeps per net is one flag, not the traced arcs, and
    /// removing a net re-traces it to exactly zero demand.
    #[test]
    fn per_net_state_does_not_scale_with_wirelength() {
        let mut ctx = example_context();
        let lut = ctx.id("LUT6");
        let (drv, sink) = (
            ctx.design.add_cell(ctx.id("drv"), lut),
            ctx.design.add_cell(ctx.id("sink"), lut),
        );
        let (out, inp) = (ctx.id("F"), ctx.id("I[0]"));
        let net = ctx.design.add_net(ctx.id("n"));
        ctx.design
            .cell_edit(drv)
            .add_port(out, PortType::Out)
            .set_port_net(out, Some(net), None);
        ctx.design.net_edit(net).set_driver(drv, out);
        let user = ctx.design.net_edit(net).add_user(sink, inp);
        ctx.design
            .cell_edit(sink)
            .add_port(inp, PortType::In)
            .set_port_net(inp, Some(net), Some(user));
        let far = ctx.chipdb().width() - 2;
        for (cell, xy) in [(drv, 1), (sink, far)] {
            let bel = ctx
                .bucket_bel_at(lut, Loc::new(xy, xy, 0))
                .expect("LUT slot");
            assert!(ctx.bind_bel(bel, cell, PlaceStrength::Placer));
        }

        let mut cache = CongestionCache::new(&ctx);
        assert_eq!(cache.applied.len(), 1);
        let total = |c: &CongestionCache| -> f64 {
            c.east_demand.iter().chain(&c.south_demand).flatten().sum()
        };
        assert!(total(&cache) > 0.0);

        cache.remove_nets(&ctx, &[net]);
        assert!(cache.applied.is_empty());
        assert_eq!(total(&cache), 0.0);
        cache.remove_nets(&ctx, &[net]);
        assert_eq!(total(&cache), 0.0);
    }
}
