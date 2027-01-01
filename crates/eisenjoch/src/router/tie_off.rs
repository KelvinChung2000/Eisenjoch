//! Post-route configuration of resources the design leaves unused. A mux
//! that the design leaves unused selects its all-zero input and an unused BEL keeps its
//! all-zero mode, which can close a combinational loop. A tie-off route binds a
//! constant net onto such a mux; a placeholder cell sets features on such a BEL.

use std::collections::VecDeque;

use rustc_hash::{FxHashMap, FxHashSet};

use super::net::{bind_net_tree, resolve_source_wire, source_wire_const_value, BindError};
use crate::chipdb::{BelId, Direction, EveryArc, PipArc, PipId, WireId};
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::{CellId, NetId, Property};

#[derive(Debug, thiserror::Error)]
pub enum TieOffError {
    #[error("net {net} has no placed driver on a constant wire")]
    NotConstant { net: String },
    #[error("every candidate wire belongs to another net")]
    NoFreeCandidate,
    #[error("no chain of free wires reaches a candidate from a constant wire")]
    Unreachable,
    #[error("binding the tie-off failed: {0}")]
    Bind(#[from] BindError),
}

/// Bind `net` from the nearest constant wire of its value onto one of `candidates`,
/// through wires no net holds, and return the candidate it reaches. The driver's own
/// wire joins the tree too, as route validation requires. A candidate `net` already
/// holds is returned without binding anything.
pub fn tie_off(
    ctx: &mut Context,
    net: NetId,
    candidates: &[WireId],
) -> Result<WireId, TieOffError> {
    let (source, const_value) = constant_source(ctx, net)?;
    if let Some(&held) = candidates.iter().find(|&&wire| {
        ctx.wire_binding(wire)
            .is_some_and(|(owner, _)| owner == net)
    }) {
        return Ok(held);
    }
    let free: Vec<WireId> = candidates
        .iter()
        .copied()
        .filter(|&wire| ctx.wire_binding(wire).is_none())
        .collect();
    if free.is_empty() {
        return Err(TieOffError::NoFreeCandidate);
    }
    let (root, pips) =
        shortest_free_chain(ctx, net, const_value, &free).ok_or(TieOffError::Unreachable)?;
    let candidate = ctx
        .chipdb()
        .pip_dst_wire(*pips.last().expect("a chain holds at least one pip"));
    bind_net_tree(ctx, net, source, [])?;
    bind_net_tree(ctx, net, root, pips)?;
    Ok(candidate)
}

fn constant_source(ctx: &Context, net: NetId) -> Result<(WireId, i32), TieOffError> {
    let not_constant = || TieOffError::NotConstant {
        net: ctx.net(net).name().to_owned(),
    };
    let source = resolve_source_wire(ctx, net)
        .ok()
        .flatten()
        .ok_or_else(not_constant)?;
    match source_wire_const_value(ctx, source) {
        0 => Err(not_constant()),
        value => Ok((source, value)),
    }
}

/// Breadth-first search uphill from `targets`, returning the constant root wire
/// and its pips in order from the root down to the target they reach.
fn shortest_free_chain(
    ctx: &Context,
    net: NetId,
    const_value: i32,
    targets: &[WireId],
) -> Option<(WireId, Vec<PipId>)> {
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let mut toward_target: FxHashMap<WireId, PipId> = FxHashMap::default();
    let mut seen: FxHashSet<WireId> = targets.iter().copied().collect();
    let mut queue: VecDeque<WireId> = targets.iter().copied().collect();
    while let Some(wire) = queue.pop_front() {
        let open = ctx.open_arcs(&EveryArc);
        for PipArc { pip, node, .. } in graph.expand(Direction::Uphill, graph.node(wire), &open) {
            if ctx.pip_binding(pip).is_some() {
                continue;
            }
            let source = graph.wire(node);
            let owner = ctx.wire_binding(source).map(|(owner, _)| owner);
            if source_wire_const_value(ctx, source) == const_value
                && owner.is_none_or(|owner| owner == net)
            {
                let mut pips = vec![pip];
                let mut reached = wire;
                while let Some(&next) = toward_target.get(&reached) {
                    pips.push(next);
                    reached = chipdb.pip_dst_wire(next);
                }
                return Some((source, pips));
            }
            if owner.is_none() && seen.insert(source) {
                toward_target.insert(source, pip);
                queue.push_back(source);
            }
        }
    }
    None
}

/// Bind a cell of `bel`'s own type with each of `features` set to 1, so the FASM writer
/// configures a BEL the design leaves unused. Returns `None`, adding nothing, when a cell
/// already holds `bel`.
pub fn configure_unused_bel(ctx: &mut Context, bel: BelId, features: &[&str]) -> Option<CellId> {
    if ctx.bel_slot(bel).is_some_and(Option::is_some) {
        return None;
    }
    let chipdb = ctx.chipdb();
    let name = format!(
        "$config_loops${}/{}",
        chipdb.tile_name(bel.tile()),
        chipdb.bel_name(bel)
    );
    let bel_type = chipdb.bel_type(bel).to_owned();
    let cell = ctx.design.add_cell(ctx.id(&name), ctx.id(&bel_type));
    for &feature in features {
        let key = ctx.id(feature);
        ctx.design
            .cell_edit(cell)
            .set_param(key, Property::bit_vector("1"));
    }
    assert!(
        ctx.bind_bel(bel, cell, PlaceStrength::Locked),
        "{name} binds to its free BEL"
    );
    Some(cell)
}
