use crate::chipdb::BelId;
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::metrics::net_hpwl;
use crate::netlist::{CellId, NetId};
use crate::placer::legalize::common::cluster_slots;
use crate::placer::refine::displaced_root_bel;
use rayon::prelude::*;
use rustc_hash::FxHashSet;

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

struct Move {
    cell: CellId,
    from: BelId,
    to: BelId,
}

/// A swap that is applied. Negative deltas are improvements.
pub struct Swap {
    pub delta_cost: f64,
    pub delta_congestion: f64,
    moves: Vec<Move>,
    affected_nets: Vec<NetId>,
}

/// Move `cell` to `target` with the rest of its cluster. An occupant takes the BEL of the
/// cell that displaces it, and brings its own cluster. `None` leaves the placement alone:
/// the cell has no BEL or is there already, or some cell cannot make its move.
pub fn try_swap(
    ctx: &mut Context,
    cell: CellId,
    target: BelId,
    mut congestion: Option<&mut CongestionCache>,
) -> Option<Swap> {
    ctx.design.cell(cell).bel.filter(|&bel| bel != target)?;
    let moves = moves_of_swap(ctx, cell, target)?;
    let mut affected_nets: Vec<NetId> = moves
        .iter()
        .flat_map(|step| ctx.design.cell(step.cell).ports().values())
        .filter_map(|port| port.net())
        .collect();
    affected_nets.sort_unstable();
    affected_nets.dedup();
    let mut swap = Swap {
        delta_cost: 0.0,
        delta_congestion: 0.0,
        moves,
        affected_nets,
    };

    let cost_before = hpwl_of(ctx, &swap.affected_nets);
    if let Some(cache) = &mut congestion {
        cache.remove_nets(ctx, &swap.affected_nets);
        swap.delta_congestion -= cache.total_congestion_cost();
    }
    swap.rebind(ctx, |step| (step.from, step.to));
    let is_valid = swap
        .moves
        .iter()
        .all(|step| ctx.is_bel_location_valid(step.to));
    if !is_valid {
        swap.rebind(ctx, |step| (step.to, step.from));
    }
    swap.delta_cost = hpwl_of(ctx, &swap.affected_nets) - cost_before;
    if let Some(cache) = congestion {
        cache.add_nets(ctx, &swap.affected_nets);
        swap.delta_congestion += cache.total_congestion_cost();
    }
    is_valid.then_some(swap)
}

fn moves_of_swap(ctx: &Context, cell: CellId, target: BelId) -> Option<Vec<Move>> {
    let mut moves = moves_of_unit(ctx, cell, target)?;
    let mut next = 0;
    while let Some(&Move { from, to, .. }) = moves.get(next) {
        next += 1;
        let Some(occupant) = ctx.bel(to).bound_cell().map(|occupant| occupant.id()) else {
            continue;
        };
        if moves.iter().all(|step| step.cell != occupant) {
            moves.extend(moves_of_unit(ctx, occupant, from)?);
        }
    }
    let targets: FxHashSet<BelId> = moves.iter().map(|step| step.to).collect();
    (targets.len() == moves.len()).then_some(moves)
}

/// The moves that bring `cell` to `bel` and keep the shape of its cluster. `None` if a
/// member is locked, or has no BEL of its type and in its region there.
fn moves_of_unit(ctx: &Context, cell: CellId, bel: BelId) -> Option<Vec<Move>> {
    let slots = match ctx.design.cell(cell).cluster {
        Some(root) => cluster_slots(ctx, root, displaced_root_bel(ctx, root, cell, bel)?)?,
        None => cluster_slots(ctx, cell, bel)?,
    };
    slots
        .into_iter()
        .map(|(cell, to)| {
            let info = ctx.design.cell(cell);
            let from = info.bel.filter(|_| !info.bel_strength.is_locked())?;
            info.region
                .is_none_or(|region| ctx.is_bel_in_region(to, region))
                .then_some(Move { cell, from, to })
        })
        .collect()
}

impl Swap {
    /// Demand is traced from the current positions, so `congestion` drops the nets
    /// before the cells move back.
    pub fn revert(&self, ctx: &mut Context, mut congestion: Option<&mut CongestionCache>) {
        if let Some(cache) = &mut congestion {
            cache.remove_nets(ctx, &self.affected_nets);
        }
        self.rebind(ctx, |step| (step.to, step.from));
        if let Some(cache) = congestion {
            cache.add_nets(ctx, &self.affected_nets);
        }
    }

    fn rebind(&self, ctx: &mut Context, ends: impl Fn(&Move) -> (BelId, BelId)) {
        for step in &self.moves {
            ctx.unbind_bel(ends(step).0);
        }
        for step in &self.moves {
            ctx.bind_bel(ends(step).1, step.cell, PlaceStrength::Placer);
        }
    }
}
