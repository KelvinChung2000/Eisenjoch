//! Walks over the route tree of one net, held or planned, by the pip into each of its wires.

use rustc_hash::{FxHashMap, FxHashSet};

use super::NRouteState;
use crate::chipdb::{PipId, WireId};
use crate::context::Context;
use crate::netlist::NetId;
use crate::router::net::{RoutePlan, SinkRoute};
use crate::router::search::astar::{default_pip_cost, PathCost};
use crate::sta::{DelayBounds, InterconnectError, InterconnectModel};

pub(super) fn plan_parents(ctx: &Context, plan: &RoutePlan) -> FxHashMap<WireId, PipId> {
    let chipdb = ctx.chipdb();
    plan.sink_routes
        .iter()
        .flat_map(|route| &route.pips)
        .map(|&pip| (chipdb.pip_dst_wire(pip), pip))
        .collect()
}

/// The pip into each wire the net holds or `routes` adds.
pub(super) fn tree_parents(
    ctx: &Context,
    net: NetId,
    routes: &[SinkRoute],
) -> FxHashMap<WireId, PipId> {
    let held = ctx
        .design
        .net(net)
        .wires
        .iter()
        .filter_map(|(&wire, entry)| entry.pip.map(|pip| (wire, pip)));
    let planned = routes
        .iter()
        .flat_map(|route| &route.pips)
        .map(|&pip| (ctx.chipdb().pip_dst_wire(pip), pip));
    held.chain(planned).collect()
}

pub(super) fn tree_parent(
    ctx: &Context,
    parents: &FxHashMap<WireId, PipId>,
    wire: WireId,
) -> Option<PipId> {
    if let Some(&pip) = parents.get(&wire) {
        return Some(pip);
    }
    let mut found = None;
    ctx.chipdb().node_wires_cb(wire, |peer| {
        if found.is_none() {
            found = parents.get(&peer).copied();
        }
    });
    found
}

/// Each wire on the way from `wire` up to the root of its tree, with the pip into it.
pub(super) fn climb<'a>(
    ctx: &'a Context,
    parents: &'a FxHashMap<WireId, PipId>,
    wire: WireId,
) -> impl Iterator<Item = (WireId, PipId)> + 'a {
    let step = |wire| Some((wire, tree_parent(ctx, parents, wire)?));
    std::iter::successors(step(wire), move |&(_, pip)| {
        step(ctx.chipdb().pip_src_wire(pip))
    })
}

/// The routes to `sinks` along `parents`, each cut back to the pips no
/// earlier one already holds.
pub(super) fn kept_routes(
    ctx: &Context,
    parents: &FxHashMap<WireId, PipId>,
    sinks: &[WireId],
) -> Vec<SinkRoute> {
    let mut kept_pips: FxHashSet<PipId> = FxHashSet::default();
    sinks
        .iter()
        .map(|&sink_wire| {
            let mut pips: Vec<PipId> = climb(ctx, parents, sink_wire)
                .map(|(_, pip)| pip)
                .take_while(|&pip| kept_pips.insert(pip))
                .collect();
            pips.reverse();
            SinkRoute { sink_wire, pips }
        })
        .collect()
}

/// The plan's connections that cross no overused wire and whose sink `keeps`, or `None` when
/// those are all.
pub(super) fn kept_where(
    ctx: &Context,
    state: &NRouteState,
    plan: &RoutePlan,
    keeps: impl Fn(WireId) -> bool,
) -> Option<Vec<SinkRoute>> {
    let parents = plan_parents(ctx, plan);
    let kept: Vec<WireId> = plan
        .sink_routes
        .iter()
        .map(|route| route.sink_wire)
        .filter(|&sink| keeps(sink) && !walks_overused_wire(ctx, state, &parents, sink))
        .collect();
    (kept.len() < plan.sink_routes.len()).then(|| kept_routes(ctx, &parents, &kept))
}

/// The plan's connections that cross no overused wire, or `None` when none does.
pub(super) fn legal_routes(
    ctx: &Context,
    state: &NRouteState,
    plan: &RoutePlan,
) -> Option<Vec<SinkRoute>> {
    kept_where(ctx, state, plan, |_| true)
}

/// Whether the path from `sink` up through `parents` crosses a wire that
/// more than one net uses: the arcs upstream nextpnr router2 rips up.
pub(super) fn walks_overused_wire(
    ctx: &Context,
    state: &NRouteState,
    parents: &FxHashMap<WireId, PipId>,
    sink: WireId,
) -> bool {
    let mut cursor = sink;
    for _ in 0..=parents.len() {
        if state.usage(cursor) > 1 {
            return true;
        }
        match tree_parent(ctx, parents, cursor) {
            Some(pip) => cursor = ctx.chipdb().pip_src_wire(pip),
            None => return false,
        }
    }
    panic!("the route tree toward {sink:?} holds a cycle")
}

/// Delay cost from the net's source to each of `tree_wires`.
pub(super) fn delays_from_source(
    ctx: &Context,
    net: NetId,
    routes: &[SinkRoute],
    tree_wires: &FxHashSet<WireId>,
) -> FxHashMap<WireId, PathCost> {
    let parents = tree_parents(ctx, net, routes);
    let mut delays: FxHashMap<WireId, PathCost> = FxHashMap::default();
    for &wire in tree_wires {
        let mut unsettled = Vec::new();
        let mut cursor = wire;
        let mut delay = loop {
            if let Some(&delay) = delays.get(&cursor) {
                break delay;
            }
            let Some(pip) = tree_parent(ctx, &parents, cursor) else {
                delays.insert(cursor, 0);
                break 0;
            };
            unsettled.push((cursor, pip));
            cursor = ctx.chipdb().pip_src_wire(pip);
        };
        for (wire, pip) in unsettled.into_iter().rev() {
            delay += PathCost::from(default_pip_cost(ctx, pip));
            delays.insert(wire, delay);
        }
    }
    delays
}

/// The canonical wire of every node the plan's tree holds, one per node.
pub(super) fn plan_wires(ctx: &Context, plan: &RoutePlan, roots: &[WireId]) -> Vec<WireId> {
    let chipdb = ctx.chipdb();
    let wires: FxHashSet<WireId> = std::iter::once(plan.source_wire)
        .chain(roots.iter().copied())
        .chain(
            plan.sink_routes
                .iter()
                .flat_map(|route| route.pips.iter().map(|&pip| chipdb.pip_dst_wire(pip))),
        )
        .collect();
    for &wire in &wires {
        assert_eq!(
            chipdb.canonical_wire(wire),
            wire,
            "net {:?} plans {wire:?}, which is not the canonical wire of its node",
            plan.net
        );
    }
    wires.into_iter().collect()
}

pub(super) fn plan_delay(
    ctx: &Context,
    model: &InterconnectModel,
    plan: &RoutePlan,
    parents: &FxHashMap<WireId, PipId>,
    sink_wire: WireId,
) -> Result<DelayBounds, InterconnectError> {
    let chipdb = ctx.chipdb();
    let source_node = chipdb.node_id(plan.source_wire);
    let at_source = |wire: WireId| {
        wire == plan.source_wire || (source_node.is_some() && chipdb.node_id(wire) == source_node)
    };
    let mut delay = DelayBounds::ZERO;
    let mut wire = sink_wire;
    for _ in 0..=parents.len() {
        if at_source(wire) {
            return Ok(delay);
        }
        let pip = tree_parent(ctx, parents, wire).expect("a plan leads every sink to its source");
        delay = delay
            + model
                .pip_delay(chipdb, pip)
                .ok_or(InterconnectError::ClasslessPip { pip })?;
        wire = chipdb.pip_src_wire(pip);
    }
    panic!("the parent chain of a plan has no cycle");
}
