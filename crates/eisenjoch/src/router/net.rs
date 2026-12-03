//! One net's route: the plan a router computes, binding and ripping it up in the
//! context, and the source, sink and constant-network wires a router starts from.

use crate::chipdb::{PipId, WireId};
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::NetId;
use rustc_hash::FxHashMap;
use std::collections::hash_map::Entry;

/// A net's computed route, before binding.
pub struct RoutePlan {
    pub net: NetId,
    pub source_wire: WireId,
    pub sink_routes: Vec<SinkRoute>,
}

/// Path from the routing tree to one sink wire.
pub struct SinkRoute {
    pub sink_wire: WireId,
    pub pips: Vec<PipId>,
}

/// The net's driver wire, or `Ok(None)` if it has no connected driver; binds nothing.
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

/// Why [`bind_net_tree`] refused a tree; it binds nothing then.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BindError {
    #[error("wire {0:?} belongs to another net")]
    Foreign(WireId),
    #[error("pip {pip:?} drives wire {wire:?}, which the net already holds through pip {held:?}")]
    SecondDriver {
        wire: WireId,
        held: PipId,
        pip: PipId,
    },
}

/// The router error for a plan of `net` that [`bind_net_tree`] refused at commit.
pub fn commit_error(ctx: &Context, net: NetId, error: BindError) -> super::RouterError {
    let net = ctx.name_of(ctx.net(net).name_id()).to_owned();
    let wire_name = |wire: WireId| ctx.chipdb().wire_name(wire).to_owned();
    match error {
        BindError::Foreign(wire) => super::RouterError::CommitRejected {
            net,
            wire: wire_name(wire),
        },
        BindError::SecondDriver { wire, held, pip } => super::RouterError::SecondDriver {
            net,
            wire: wire_name(wire),
            held,
            pip,
        },
    }
}

/// Binds the plan atomically, or changes nothing and returns why not.
pub fn apply_route_plan(ctx: &mut Context, plan: &RoutePlan) -> Result<(), BindError> {
    let pips = plan
        .sink_routes
        .iter()
        .flat_map(|sink| sink.pips.iter().copied());
    bind_net_tree(ctx, plan.net, plan.source_wire, pips)
}

/// Binds `source_wire` and every pip of a routing tree to `net` atomically. It
/// changes nothing and fails when a wire (or node-equivalent) belongs to another
/// net, or when a pip drives a wire that the net or the tree already drives
/// through a different pip.
pub fn bind_net_tree<I>(
    ctx: &mut Context,
    net: NetId,
    source_wire: WireId,
    pips: I,
) -> Result<(), BindError>
where
    I: IntoIterator<Item = PipId>,
    I::IntoIter: Clone,
{
    let pips = pips.into_iter();
    // Check everything first: a rollback would unbind reused wires and destroy
    // older reservations or tree branches.
    let db = ctx.chipdb();
    let wires = std::iter::once(source_wire).chain(pips.clone().map(|pip| db.pip_dst_wire(pip)));
    for wire in wires {
        if ctx
            .wire_binding(wire)
            .is_some_and(|(owner, _)| owner != net)
        {
            return Err(BindError::Foreign(wire));
        }
    }
    let mut drivers: FxHashMap<WireId, PipId> = ctx
        .net(net)
        .wires()
        .iter()
        .filter_map(|(&wire, entry)| entry.pip.map(|pip| (wire, pip)))
        .collect();
    for pip in pips.clone() {
        let wire = db.pip_dst_wire(pip);
        match drivers.entry(wire) {
            Entry::Occupied(held) if *held.get() != pip => {
                return Err(BindError::SecondDriver {
                    wire,
                    held: *held.get(),
                    pip,
                });
            }
            Entry::Occupied(_) => {}
            Entry::Vacant(slot) => {
                slot.insert(pip);
            }
        }
    }

    if ctx.wire_binding(source_wire).is_none() {
        ctx.bind_wire(source_wire, net, PlaceStrength::Strong);
    }
    if !ctx.net(net).wires().contains_key(&source_wire) {
        ctx.design
            .net_edit(net)
            .add_wire(source_wire, None, PlaceStrength::Strong);
    }
    for pip in pips {
        let dst = ctx.chipdb().pip_dst_wire(pip);
        ctx.bind_wire(dst, net, PlaceStrength::Strong);
        ctx.bind_pip(pip, net, PlaceStrength::Strong);
        ctx.design
            .net_edit(net)
            .add_wire(dst, Some(pip), PlaceStrength::Strong);
    }
    Ok(())
}

pub fn collect_routable_nets(ctx: &Context) -> Vec<NetId> {
    ctx.design
        .iter_net_indices()
        .filter(|&net_idx| {
            let net = ctx.net(net_idx);
            net.is_alive() && net.has_driver() && net.num_users() > 0
        })
        .collect()
}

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

/// Sink wires of the net's users, skipping unconnected or unplaced ones. Fails with
/// [`super::RouterError::SinkWireMissing`] for a placed user whose BEL has no wire for its port.
pub fn collect_sink_wires(
    ctx: &Context,
    net_idx: NetId,
) -> Result<Vec<WireId>, super::RouterError> {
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
        let sink_wire =
            user_bel
                .pin_wire(user.port)
                .ok_or_else(|| super::RouterError::SinkWireMissing {
                    net: ctx.name_of(net.name_id()).to_owned(),
                    cell: user_cell.name().to_owned(),
                    port: ctx.name_of(user.port).to_owned(),
                })?;
        sink_wires.push(sink_wire.id());
    }
    Ok(sink_wires)
}

/// Every wire with the given `const_value`: extra sources for a GND/VCC net, since
/// each tile ties its own constant wire into its switch matrix.
pub fn collect_constant_source_wires(ctx: &Context, const_value: i32) -> Vec<WireId> {
    ctx.chipdb()
        .wires()
        .filter(|&wire| ctx.chipdb().wire_info(wire).const_value == const_value)
        .collect()
}

/// Nonzero when the driver wire is a constant (GND/VCC) wire.
pub fn source_wire_const_value(ctx: &Context, source_wire: WireId) -> i32 {
    ctx.chipdb().wire_info(source_wire).const_value
}

/// The uphill PIP from `sink` whose source is the switch matrix's tied wire with
/// `const_value`, letting constant nets skip A*. `None` means no tied wire there;
/// callers fall back to generic routing.
pub fn find_local_const_pip(ctx: &Context, sink: WireId, const_value: i32) -> Option<PipId> {
    let chipdb = ctx.chipdb();
    let mut result: Option<PipId> = None;
    chipdb.pips_uphill_cb(sink, |pip| {
        if result.is_none()
            && ctx.check_pip_avail(pip)
            && chipdb.wire_info(chipdb.pip_src_wire(pip)).const_value == const_value
        {
            result = Some(pip);
        }
    });
    result
}

/// True iff `net`'s placed driver sits on a BEL the chipdb flags global
/// ([`crate::chipdb::ChipDb::bel_is_global`]), so it uses dedicated global routing.
pub fn is_global_net(ctx: &Context, net: NetId) -> bool {
    ctx.net(net)
        .driver_cell_port()
        .and_then(|d| ctx.cell(d.cell).bel())
        .is_some_and(|bel| ctx.bel_global_buf(bel.id()))
}

/// True iff every placed, connected sink of the net has a wire and that wire is in its routing tree.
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
            return false;
        };
        if !net.wires().contains_key(&sink_wv.id()) {
            return false;
        }
    }
    true
}

/// A net's wire/pip pairs, enough to restore it after a failed rip-up and retry;
/// node-equivalent wires are re-derived at restore time.
pub(crate) struct NetSnapshot {
    pub(crate) net: NetId,
    pub(crate) wires: Vec<(WireId, Option<PipId>)>,
}

pub(crate) fn snapshot_net(ctx: &Context, net: NetId) -> NetSnapshot {
    let wires: Vec<(WireId, Option<PipId>)> = ctx
        .net(net)
        .wires()
        .iter()
        .map(|(&w, pm)| (w, pm.pip))
        .collect();
    NetSnapshot { net, wires }
}

/// False if a wire cannot be re-bound, which means corrupted state: a hard error.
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
