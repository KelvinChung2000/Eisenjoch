//! One net's route: the plan a router computes, binding and ripping it up in the
//! context, and the source, sink and constant-network wires a router starts from.

use crate::chipdb::{ChipDb, PipId, WireId};
use crate::common::PlaceStrength;
use crate::context::{Context, PinWireFault};
use crate::netlist::{NetId, PipMap};
use rustc_hash::{FxHashMap, FxHashSet};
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

    let src_wire = ctx.cell_pin_wire(driver_pin).map_err(|fault| {
        let net_name = ctx.name_of(net_name);
        super::RouterError::Generic(match fault {
            PinWireFault::Unplaced => format!("Driver cell for net {net_name} is not placed"),
            PinWireFault::NoWire => format!("Cannot find driver wire for net {net_name}"),
        })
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

/// Binds the plan and its [`constant_roots`] atomically, or changes nothing and returns why not.
pub fn apply_route_plan(ctx: &mut Context, plan: &RoutePlan) -> Result<(), BindError> {
    let roots = constant_roots(ctx, plan);
    if let Some(&taken) = roots.iter().find(|&&root| ctx.wire_binding(root).is_some()) {
        return Err(BindError::Foreign(taken));
    }
    let pips = plan
        .sink_routes
        .iter()
        .flat_map(|sink| sink.pips.iter().copied());
    bind_net_tree(ctx, plan.net, plan.source_wire, pips)?;
    for root in roots {
        ctx.bind_wire(root, plan.net, PlaceStrength::Strong);
        ctx.design
            .net_edit(plan.net)
            .add_wire(root, None, PlaceStrength::Strong);
    }
    Ok(())
}

/// Every wire a source-to-sink pip chain holds, its root included.
pub(crate) fn path_wires<'a>(
    chipdb: &'a ChipDb,
    pips: &'a [PipId],
) -> impl Iterator<Item = WireId> + 'a {
    pips.first()
        .map(|&pip| chipdb.pip_src_wire(pip))
        .into_iter()
        .chain(pips.iter().map(|&pip| chipdb.pip_dst_wire(pip)))
}

/// The tied wires, other than the source, that a constant net's plan starts at and the net
/// does not hold yet.
pub(crate) fn constant_roots(ctx: &Context, plan: &RoutePlan) -> Vec<WireId> {
    let chipdb = ctx.chipdb();
    let const_val = source_wire_const_value(ctx, plan.source_wire);
    if const_val == 0 {
        return Vec::new();
    }
    let roots: FxHashSet<WireId> = plan
        .sink_routes
        .iter()
        .filter_map(|route| route.pips.first())
        .map(|&pip| chipdb.pip_src_wire(pip))
        .filter(|&wire| wire != plan.source_wire && source_wire_const_value(ctx, wire) == const_val)
        .filter(|&wire| ctx.wire_binding(wire).map(|(owner, _)| owner) != Some(plan.net))
        .collect();
    roots.into_iter().collect()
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
/// [`super::RouterError::SinkWireMissing`] for a placed user with no wire for its port.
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
        let sink_wire = match ctx.cell_pin_wire(*user) {
            Ok(wire) => wire,
            Err(PinWireFault::Unplaced) => continue,
            Err(PinWireFault::NoWire) => {
                return Err(super::RouterError::SinkWireMissing {
                    net: ctx.name_of(net.name_id()).to_owned(),
                    cell: ctx.cell(user.cell).name().to_owned(),
                    port: ctx.name_of(user.port).to_owned(),
                })
            }
        };
        sink_wires.push(sink_wire);
    }
    Ok(sink_wires)
}

/// Nonzero when the driver wire is a constant (GND/VCC) wire.
pub fn source_wire_const_value(ctx: &Context, source_wire: WireId) -> i32 {
    ctx.chipdb().wire_info(source_wire).const_value
}

/// The value of the constant net `net`, or `None` for a net whose driver wire is not tied.
pub(crate) fn net_const_value(
    ctx: &Context,
    net: NetId,
) -> Result<Option<i32>, super::RouterError> {
    let source = resolve_source_wire(ctx, net)?;
    Ok(source
        .map(|wire| source_wire_const_value(ctx, wire))
        .filter(|&value| value != 0))
}

/// True iff a net other than `net` is bound to `wire`.
pub(crate) fn is_taken(ctx: &Context, wire: WireId, net: NetId) -> bool {
    ctx.wire_binding(wire)
        .is_some_and(|(owner, _)| owner != net)
}

/// The wires a search may grow `net` from: those it holds and `source_wire`.
pub(crate) fn net_tree(ctx: &Context, net: NetId, source_wire: WireId) -> FxHashSet<WireId> {
    ctx.net(net)
        .wire_ids()
        .chain(std::iter::once(source_wire))
        .collect()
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
        let sink_wire = match ctx.cell_pin_wire(*user) {
            Ok(wire) => wire,
            Err(PinWireFault::Unplaced) => continue,
            Err(PinWireFault::NoWire) => return false,
        };
        if !net.wires().contains_key(&sink_wire) {
            return false;
        }
    }
    true
}

/// A net's routing tree, enough to restore it after a failed rip-up and retry.
pub(crate) struct NetSnapshot {
    pub(crate) net: NetId,
    pub(crate) wires: FxHashMap<WireId, PipMap>,
}

pub(crate) fn snapshot_net(ctx: &Context, net: NetId) -> NetSnapshot {
    let wires = ctx
        .net(net)
        .wires()
        .iter()
        .map(|(&wire, entry)| (wire, entry.clone()))
        .collect();
    NetSnapshot { net, wires }
}

/// Binds the snapshot's wires and pips at their old strengths. Panics if another net took one
/// since, which a router that unroutes what it bound cannot cause.
pub(crate) fn restore_net(ctx: &mut Context, snapshot: &NetSnapshot) {
    let net = snapshot.net;
    for (&wire, &PipMap { pip, strength }) in &snapshot.wires {
        ctx.try_bind_wire_node(wire, net, strength)
            .unwrap_or_else(|wire| panic!("another net took {wire:?} from {net:?}"));
        if let Some(pip) = pip {
            ctx.bind_pip(pip, net, strength);
        }
        ctx.design.net_edit(net).add_wire(wire, pip, strength);
    }
}
