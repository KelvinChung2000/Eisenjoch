//! One net's route: the plan a router computes, binding and ripping it up in the
//! context, and the source, sink and constant-network wires a router starts from.

use crate::chipdb::{PipId, WireId};
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::NetId;

// ---------------------------------------------------------------------------
// Route plan types (pure computation output, no Context mutation)
// ---------------------------------------------------------------------------

/// Computed route for a single net, before binding.
pub struct RoutePlan {
    pub net: NetId,
    pub source_wire: WireId,
    pub sink_routes: Vec<SinkRoute>,
}

/// Computed path from the routing tree to a single sink wire.
pub struct SinkRoute {
    pub sink_wire: WireId,
    pub pips: Vec<PipId>,
}

/// Read-only source wire resolution (no binding).
///
/// Returns the driver wire for a net, or `Ok(None)` if it has no connected driver.
pub fn resolve_source_wire(
    ctx: &Context,
    net_idx: NetId,
) -> Result<Option<WireId>, super::RouterError> {
    let net = ctx.net(net_idx);
    let net_name = net.name_id();

    let Some(driver_pin) = net.driver_cell_port() else {
        return Ok(None);
    };

    let driver_cell = ctx.cell(driver_pin.cell);
    let driver_bel = match driver_cell.bel() {
        Some(bel) => bel,
        None => {
            return Err(super::RouterError::Generic(format!(
                "Driver cell for net {} is not placed",
                ctx.name_of(net_name)
            )));
        }
    };

    let src_wire = driver_bel
        .pin_wire(driver_pin.port)
        .map(|w| w.id())
        .ok_or_else(|| {
            super::RouterError::Generic(format!(
                "Cannot find driver wire for net {}",
                ctx.name_of(net_name)
            ))
        })?;

    Ok(Some(src_wire))
}

/// Apply a computed RoutePlan by binding source wire, PIPs, and dest wires.
///
/// Binds atomically: if any wire (including any of its node-equivalents) is
/// already claimed by a different net, return that wire and preserve all
/// bindings, including same-net pin reservations and existing branches.
pub fn apply_route_plan(ctx: &mut Context, plan: &RoutePlan) -> Result<(), WireId> {
    // Check the complete plan before modifying the context. A rollback that
    // unbinds a reused wire can destroy an older reservation or tree branch.
    let pips = || {
        plan.sink_routes
            .iter()
            .flat_map(|sink| sink.pips.iter().copied())
    };
    let db = ctx.chipdb();
    let wires = std::iter::once(plan.source_wire).chain(pips().map(|pip| db.pip_dst_wire(pip)));
    for wire in wires {
        if ctx
            .wire_binding(wire)
            .is_some_and(|(owner, _)| owner != plan.net)
        {
            return Err(wire);
        }
    }

    if ctx.wire_binding(plan.source_wire).is_none() {
        ctx.bind_wire(plan.source_wire, plan.net, PlaceStrength::Strong);
    }
    if !ctx.net(plan.net).wires().contains_key(&plan.source_wire) {
        ctx.design
            .net_edit(plan.net)
            .add_wire(plan.source_wire, None, PlaceStrength::Strong);
    }
    for pip in pips() {
        let dst = ctx.chipdb().pip_dst_wire(pip);
        ctx.bind_wire(dst, plan.net, PlaceStrength::Strong);
        ctx.bind_pip(pip, plan.net, PlaceStrength::Strong);
        ctx.design
            .net_edit(plan.net)
            .add_wire(dst, Some(pip), PlaceStrength::Strong);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Net collection helpers
// ---------------------------------------------------------------------------

/// Collect all net indices that need routing.
///
/// A net needs routing if it has a connected driver and at least one user.
pub fn collect_routable_nets(ctx: &Context) -> Vec<NetId> {
    ctx.design
        .iter_net_indices()
        .filter(|&net_idx| {
            let net = ctx.net(net_idx);
            net.is_alive() && net.has_driver() && net.num_users() > 0
        })
        .collect()
}

/// Bind a sequence of PIPs as the route for a net.
///
/// For each PIP in the path, binds the PIP and its destination wire to the
/// given net, and records the routing in the net's wire map.
pub fn bind_route(ctx: &mut Context, net_idx: NetId, path: &[PipId]) {
    for &pip in path {
        let dst_wire = ctx.pip(pip).dst_wire().id();
        ctx.bind_pip(pip, net_idx, PlaceStrength::Strong);
        ctx.bind_wire(dst_wire, net_idx, PlaceStrength::Strong);
        ctx.design
            .net_edit(net_idx)
            .add_wire(dst_wire, Some(pip), PlaceStrength::Strong);
    }
}

/// Rip up (unroute) a net by unbinding all its wires and PIPs.
pub fn unroute_net(ctx: &mut Context, net_idx: NetId) {
    let net = ctx.net(net_idx);
    let entries: Vec<(WireId, Option<PipId>)> = net
        .wires()
        .iter()
        .map(|(&wire, pm)| (wire, pm.pip))
        .collect();

    for (wire, pip) in entries {
        ctx.unbind_wire(wire);
        if let Some(pip) = pip {
            ctx.unbind_pip(pip);
        }
    }

    ctx.design.net_edit(net_idx).clear_wires();
}

/// Collect the sink wires for all users of a net.
///
/// Resolves each user's BEL pin to a wire via the view API.
/// Skips unconnected or unplaced users.
pub fn collect_sink_wires(ctx: &Context, net_idx: NetId) -> Vec<WireId> {
    let net = ctx.net(net_idx);
    let mut sink_wires = Vec::with_capacity(net.num_users());
    for user in net.users() {
        if !user.is_valid() {
            continue;
        }
        let user_cell_idx = user.cell;
        let user_cell = ctx.cell(user_cell_idx);
        let user_bel = match user_cell.bel() {
            Some(bel) => bel,
            None => continue,
        };
        if let Some(sink_wire) = user_bel.pin_wire(user.port) {
            sink_wires.push(sink_wire.id());
        }
    }
    sink_wires
}

/// Collect all wires across the chip that have a given nonzero `const_value`.
///
/// These serve as additional routing sources for constant nets (GND/VCC),
/// since each tile has its own constant wire connected to the local switch matrix.
pub fn collect_constant_source_wires(ctx: &Context, const_value: i32) -> Vec<WireId> {
    ctx.chipdb()
        .wires()
        .filter(|&wire| ctx.chipdb().wire_info(wire).const_value == const_value)
        .collect()
}

/// Get the `const_value` of a net's driver wire, or 0 if not a constant net.
///
/// A nonzero return means the net is driven by a constant wire (GND/VCC).
pub fn source_wire_const_value(ctx: &Context, source_wire: WireId) -> i32 {
    ctx.chipdb().wire_info(source_wire).const_value
}

/// Find the single uphill PIP from `sink` whose source wire has the matching
/// `const_value` (typically the tile's tied GND/VCC in the local switch matrix).
///
/// Real FPGA switch matrices expose GND/VCC as locally-tied wires, so every
/// const-net sink can be reached via exactly one PIP from a neighbour wire.
/// Callers use this to bypass multi-source A* for constant nets entirely:
/// the path is deterministic, O(|pips_uphill|), and always succeeds when the
/// chipdb encodes the switch-matrix const wires (verified on xc7_large:
/// 320/320 const sinks reach a matching const wire in exactly one uphill hop).
///
/// Returns `None` only when the sink's switch matrix genuinely has no tied
/// wire — callers should fall back to generic routing in that case.
pub fn find_local_const_pip(ctx: &Context, sink: WireId, const_value: i32) -> Option<PipId> {
    let chipdb = ctx.chipdb();
    let mut result: Option<PipId> = None;
    chipdb.pips_uphill_cb(sink, |pip| {
        if result.is_none() && chipdb.wire_info(chipdb.pip_src_wire(pip)).const_value == const_value
        {
            result = Some(pip);
        }
    });
    result
}

/// True iff `net` is driven by a global buffer: a placed driver on a BEL the
/// chipdb flags global (see [`crate::chipdb::ChipDb::bel_is_global`]). Such a
/// net reaches its sinks over dedicated global routing, wherever they are.
pub fn is_global_net(ctx: &Context, net: NetId) -> bool {
    ctx.net(net)
        .driver_cell_port()
        .and_then(|d| ctx.cell(d.cell).bel())
        .is_some_and(|bel| ctx.bel_global_buf(bel.id()))
}

/// True iff every valid sink of `net` is in the net's routing tree. Used to
/// identify nets the primary pass left partially unrouted so the cleanup A*
/// can finish them.
pub(crate) fn net_fully_routed(ctx: &Context, net_id: NetId) -> bool {
    let net = ctx.net(net_id);
    for user in net.users().iter() {
        if !user.is_valid() {
            continue;
        }
        let Some(bel) = ctx.cell(user.cell).bel() else {
            continue;
        };
        let Some(sink_wv) = bel.pin_wire(user.port) else {
            continue;
        };
        if !net.wires().contains_key(&sink_wv.id()) {
            return false;
        }
    }
    true
}

/// Snapshot of a net's routed state, sufficient to restore it if rip-up+retry
/// fails. Captures the wire/pip pairs the net owned via `apply_route_plan`;
/// node-equivalent wires are re-derived from the chipdb at restore time.
pub(crate) struct NetSnapshot {
    pub(crate) net: NetId,
    pub(crate) wires: Vec<(WireId, Option<PipId>)>,
}

/// Capture a net's current routing so it can be restored by `restore_net`.
pub(crate) fn snapshot_net(ctx: &Context, net: NetId) -> NetSnapshot {
    let wires: Vec<(WireId, Option<PipId>)> = ctx
        .net(net)
        .wires()
        .iter()
        .map(|(&w, pm)| (w, pm.pip))
        .collect();
    NetSnapshot { net, wires }
}

/// Re-apply a snapshot after a failed rip-up attempt. Returns false if any
/// wire re-bind fails (which would indicate external state corruption — the
/// caller should treat this as a hard error).
pub(crate) fn restore_net(ctx: &mut Context, snap: &NetSnapshot) -> bool {
    for (wire, pip) in &snap.wires {
        if ctx
            .try_bind_wire_node(*wire, snap.net, PlaceStrength::Strong)
            .is_err()
        {
            return false;
        }
        if let Some(p) = pip {
            ctx.bind_pip(*p, snap.net, PlaceStrength::Strong);
        }
        ctx.design
            .net_edit(snap.net)
            .add_wire(*wire, *pip, PlaceStrength::Strong);
    }
    true
}
