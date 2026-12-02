use crate::chipdb::BelId;
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::metrics::net_hpwl;
use crate::netlist::{CellId, NetId};

use super::congestion::CongestionCache;

fn nets_for_cell(ctx: &Context, cell_idx: CellId) -> Vec<NetId> {
    let cell = ctx.cell(cell_idx);
    let mut nets = Vec::new();
    for pin in cell.ports() {
        if let Some(net_idx) = ctx.cell_pin(pin).net_id() {
            nets.push(net_idx);
        }
    }
    nets.sort_unstable();
    nets.dedup();
    nets
}

/// Rayon overhead outweighs the work for net lists this short.
const MAX_SERIAL_HPWL_NETS: usize = 16;

pub(super) fn hpwl_for_nets(ctx: &Context, net_indices: &[NetId]) -> f64 {
    if net_indices.len() > MAX_SERIAL_HPWL_NETS {
        use rayon::prelude::*;
        net_indices.par_iter().map(|&idx| net_hpwl(ctx, idx)).sum()
    } else {
        net_indices.iter().map(|&idx| net_hpwl(ctx, idx)).sum()
    }
}

pub struct SwapResult {
    /// Negative is an improvement.
    pub delta_cost: f64,
    /// Negative is an improvement.
    pub delta_congestion: f64,
    pub performed: bool,
    pub affected_nets: Vec<NetId>,
}

impl SwapResult {
    pub(super) fn noop() -> Self {
        Self {
            delta_cost: 0.0,
            delta_congestion: 0.0,
            performed: false,
            affected_nets: Vec::new(),
        }
    }
}

/// Move `cell_idx` to `target_bel`, swapping with any occupant, and report the
/// cost deltas. A performed move stays applied; to reject it call [`revert_swap`].
pub fn try_swap(
    ctx: &mut Context,
    cell_idx: CellId,
    target_bel: BelId,
    mut congestion: Option<&mut CongestionCache>,
) -> SwapResult {
    let cell = ctx.cell(cell_idx);
    let old_bel = cell.bel().map(|b| b.id());

    if old_bel == Some(target_bel) {
        return SwapResult::noop();
    }

    let old_bel = match old_bel {
        Some(bel) => bel,
        None => return SwapResult::noop(),
    };

    let other_cell_idx = ctx.bel(target_bel).bound_cell().map(|c| c.id());

    if let Some(oci) = other_cell_idx {
        let other_cell = ctx.cell(oci);
        if other_cell.bel_strength().is_locked() {
            return SwapResult::noop();
        }
    }

    let mut affected_nets = nets_for_cell(ctx, cell_idx);
    if let Some(oci) = other_cell_idx {
        let mut other_nets = nets_for_cell(ctx, oci);
        affected_nets.append(&mut other_nets);
        affected_nets.sort_unstable();
        affected_nets.dedup();
    }

    let cost_before = hpwl_for_nets(ctx, &affected_nets);

    let congestion_before = if let Some(ref mut cache) = congestion {
        for &net in &affected_nets {
            cache.add_net_demand(ctx, net, -1.0);
        }
        cache.total_congestion_cost()
    } else {
        0.0
    };

    ctx.unbind_bel(old_bel);
    if other_cell_idx.is_some() {
        ctx.unbind_bel(target_bel);
    }

    ctx.bind_bel(target_bel, cell_idx, PlaceStrength::Placer);

    if let Some(oci) = other_cell_idx {
        ctx.bind_bel(old_bel, oci, PlaceStrength::Placer);
    }

    let cost_after = hpwl_for_nets(ctx, &affected_nets);

    let delta_congestion = if let Some(cache) = congestion {
        for &net in &affected_nets {
            cache.add_net_demand(ctx, net, 1.0);
        }
        let congestion_after = cache.total_congestion_cost();
        congestion_after - congestion_before
    } else {
        0.0
    };

    SwapResult {
        delta_cost: cost_after - cost_before,
        delta_congestion,
        performed: true,
        affected_nets,
    }
}

/// Undo the last performed [`try_swap`].
pub fn revert_swap(
    ctx: &mut Context,
    cell_idx: CellId,
    old_bel: BelId,
    other_cell_idx: Option<CellId>,
    current_bel: BelId,
) {
    ctx.unbind_bel(current_bel);
    if let Some(oci) = other_cell_idx {
        ctx.unbind_bel(old_bel);
        ctx.bind_bel(current_bel, oci, PlaceStrength::Placer);
    }
    ctx.bind_bel(old_bel, cell_idx, PlaceStrength::Placer);
}
