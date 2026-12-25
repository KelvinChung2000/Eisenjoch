use crate::chipdb::BelId;
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::metrics::net_hpwl;
use crate::netlist::{CellId, NetId};
use rayon::prelude::*;

use super::congestion::CongestionCache;

/// Rayon overhead outweighs the work for net lists this short.
const MAX_SERIAL_HPWL_NETS: usize = 16;

fn hpwl_of(ctx: &Context, nets: &[NetId]) -> f64 {
    if nets.len() > MAX_SERIAL_HPWL_NETS {
        nets.par_iter().map(|&net| net_hpwl(ctx, net)).sum()
    } else {
        nets.iter().map(|&net| net_hpwl(ctx, net)).sum()
    }
}

/// A move that is applied. Negative deltas are improvements.
pub struct Swap {
    pub delta_cost: f64,
    pub delta_congestion: f64,
    cell: CellId,
    from: BelId,
    to: BelId,
    displaced: Option<CellId>,
    affected_nets: Vec<NetId>,
}

/// Move `cell` to `target`, swapping with any occupant. `None` leaves the placement
/// alone: the cell has no BEL, is there already, or the occupant is locked.
pub fn try_swap(
    ctx: &mut Context,
    cell: CellId,
    target: BelId,
    mut congestion: Option<&mut CongestionCache>,
) -> Option<Swap> {
    let from = ctx.design.cell(cell).bel.filter(|&bel| bel != target)?;
    let displaced = ctx.bel(target).bound_cell().map(|c| c.id());
    if displaced.is_some_and(|other| ctx.design.cell(other).bel_strength.is_locked()) {
        return None;
    }

    let mut affected_nets: Vec<NetId> = std::iter::once(cell)
        .chain(displaced)
        .flat_map(|cell| ctx.design.cell(cell).ports().values())
        .filter_map(|port| port.net())
        .collect();
    affected_nets.sort_unstable();
    affected_nets.dedup();
    let mut swap = Swap {
        delta_cost: 0.0,
        delta_congestion: 0.0,
        cell,
        from,
        to: target,
        displaced,
        affected_nets,
    };

    let cost_before = hpwl_of(ctx, &swap.affected_nets);
    if let Some(cache) = &mut congestion {
        cache.remove_nets(ctx, &swap.affected_nets);
        swap.delta_congestion -= cache.total_congestion_cost();
    }
    swap.exchange(ctx, from, target);
    swap.delta_cost = hpwl_of(ctx, &swap.affected_nets) - cost_before;
    if let Some(cache) = congestion {
        cache.add_nets(ctx, &swap.affected_nets);
        swap.delta_congestion += cache.total_congestion_cost();
    }
    Some(swap)
}

impl Swap {
    /// Demand is traced from the current positions, so `congestion` drops the nets
    /// before the cells move back.
    pub fn revert(&self, ctx: &mut Context, mut congestion: Option<&mut CongestionCache>) {
        if let Some(cache) = &mut congestion {
            cache.remove_nets(ctx, &self.affected_nets);
        }
        self.exchange(ctx, self.to, self.from);
        if let Some(cache) = congestion {
            cache.add_nets(ctx, &self.affected_nets);
        }
    }

    fn exchange(&self, ctx: &mut Context, cell_bel: BelId, other_bel: BelId) {
        ctx.unbind_bel(cell_bel);
        if self.displaced.is_some() {
            ctx.unbind_bel(other_bel);
        }
        ctx.bind_bel(other_bel, self.cell, PlaceStrength::Placer);
        if let Some(displaced) = self.displaced {
            ctx.bind_bel(cell_bel, displaced, PlaceStrength::Placer);
        }
    }
}
