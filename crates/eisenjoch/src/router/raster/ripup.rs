//! Scoped rip-up: free a stuck net by ripping up the few nets blocking its
//! shortest corridor, rerouting them, and rolling everything back on failure.

use rustc_hash::{FxHashMap, FxHashSet};

use super::sink_wires;
use crate::chipdb::{PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::{compute_bbox, BoundingBox};
use crate::netlist::NetId;
use crate::router::negotiation::NegotiationState;
use crate::router::net::{
    apply_route_plan, net_tree, path_wires, resolve_source_wire, restore_net, snapshot_net,
    unroute_net, NetSnapshot, RoutePlan, SinkRoute,
};
use crate::router::scope::RouteScope;
use crate::router::search::lookahead::Lookahead;
use crate::router::search::query::{astar_explore_net, astar_grow_net, MazeQuery};

/// Visit budget for the bindings-ignored explore that names blockers; the
/// bbox keeps its heap bounded by corridor area, not chip area.
const EXPLORE_VISIT_LIMIT: usize = 10_000_000;

/// Explore bbox margin is `max(EXPLORE_BBOX_MARGIN_MIN, span *
/// EXPLORE_BBOX_SPAN_MULT)`: wide for short nets, proportional for long ones.
const EXPLORE_BBOX_MARGIN_MIN: i32 = 60;
const EXPLORE_BBOX_SPAN_MULT: i32 = 3;

/// Visit budget for the detour and the reroute of the stuck net and its blockers, which must
/// find a way around the corridor they lost. Smaller than the explore budget since the heuristic
/// prunes; some paths need ~3M pops before it pulls tight.
pub(super) const SCOPED_REROUTE_LIMIT: usize = 5_000_000;

/// The larger side of the net's BEL bounding box, in tiles.
pub(super) fn net_span(ctx: &Context, net: NetId) -> i32 {
    let bbox = compute_bbox(ctx, net, 0);
    (bbox.x1 - bbox.x0).max(bbox.y1 - bbox.y0).max(0)
}

pub(super) fn wide_bbox(ctx: &Context, net: NetId, span: i32) -> BoundingBox {
    let margin = EXPLORE_BBOX_MARGIN_MIN.max(span * EXPLORE_BBOX_SPAN_MULT);
    compute_bbox(ctx, net, margin)
}

pub(super) fn explore_bbox(ctx: &Context, net: NetId) -> BoundingBox {
    wide_bbox(ctx, net, net_span(ctx, net))
}

/// Unroutes the net of every snapshot, then restores them all.
fn roll_back(ctx: &mut Context, snapshots: &[NetSnapshot]) {
    for snapshot in snapshots {
        unroute_net(ctx, snapshot.net);
    }
    for snapshot in snapshots {
        restore_net(ctx, snapshot);
    }
}

/// The nets other than `net` on the wires `path` enters, in a fixed order.
pub(super) fn blockers_on(ctx: &Context, net: NetId, path: &[PipId]) -> Vec<NetId> {
    let mut blockers: Vec<NetId> = path
        .iter()
        .filter_map(|&pip| ctx.wire_binding(ctx.chipdb().pip_dst_wire(pip)))
        .map(|(owner, _)| owner)
        .filter(|&owner| owner != net)
        .collect();
    blockers.sort_unstable();
    blockers.dedup();
    blockers
}

/// The net a rip-up could not reroute.
pub(super) enum Stuck {
    Net,
    Blocker,
}

/// What the searches of one sweep over the failed nets share.
#[derive(Clone, Copy)]
pub(super) struct Sweep<'a> {
    pub(super) scope: &'a RouteScope,
    pub(super) wire_penalty: &'a FxHashMap<WireId, DelayT>,
    pub(super) lookahead: &'a Lookahead,
    pub(super) reroute_limit: usize,
}

impl Sweep<'_> {
    pub(super) fn query<'q>(
        &'q self,
        net: NetId,
        src_wires: &'q FxHashSet<WireId>,
        dst_wire: WireId,
        bbox: &'q BoundingBox,
        visit_limit: Option<usize>,
    ) -> MazeQuery<'q> {
        MazeQuery {
            net,
            src_wires,
            dst_wire,
            wire_penalty: self.wire_penalty,
            bbox: Some(bbox),
            lookahead: Some(self.lookahead),
            visit_limit,
        }
    }

    /// Route every missing sink of `net` from the wires it holds, with the binding-aware cost
    /// model. Binds nothing when it returns false.
    fn complete_net(&self, ctx: &mut Context, net: NetId, bbox: &BoundingBox) -> bool {
        let Ok(Some(source_wire)) = resolve_source_wire(ctx, net) else {
            return false;
        };
        let sinks = sink_wires(ctx, net);
        if sinks.is_empty() {
            return true;
        }

        let mut tree_wires = net_tree(ctx, net, source_wire);
        let mut sink_routes = Vec::new();
        for sink_wire in sinks {
            if tree_wires.contains(&sink_wire) {
                sink_routes.push(SinkRoute::held(sink_wire));
                continue;
            }
            let query = self.query(net, &tree_wires, sink_wire, bbox, Some(self.reroute_limit));
            let Some(pips) = astar_grow_net(ctx, &query) else {
                let (tx, ty) = ctx.chipdb().tile_xy(sink_wire.tile());
                let (sx, sy) = ctx.chipdb().tile_xy(source_wire.tile());
                log::info!(
                    "    complete_net FAIL: net='{}' src=({sx},{sy}) sink=({tx},{ty}) bbox=[{},{}]x[{},{}]",
                    ctx.net(net).name(),
                    bbox.x0,
                    bbox.x1,
                    bbox.y0,
                    bbox.y1,
                );
                return false;
            };
            tree_wires.extend(path_wires(ctx.chipdb(), &pips));
            sink_routes.push(SinkRoute { sink_wire, pips });
        }

        let plan = RoutePlan {
            net,
            source_wire,
            sink_routes,
        };
        apply_route_plan(ctx, &plan).is_ok()
    }

    /// Rips `blockers` up, routes `net` with `route` and reroutes the blockers. Restores every
    /// net when one of them stays stuck.
    pub(super) fn displace<T>(
        &self,
        ctx: &mut Context,
        net: NetId,
        blockers: &[NetId],
        negotiation: &mut NegotiationState,
        route: impl FnOnce(&mut Context) -> Option<T>,
    ) -> Result<T, Stuck> {
        let snapshots: Vec<NetSnapshot> = std::iter::once(&net)
            .chain(blockers)
            .map(|&net| snapshot_net(ctx, net))
            .collect();
        for &blocker in blockers {
            self.scope.rip_up(ctx, blocker);
            negotiation.bump_rip_up(blocker);
        }
        let Some(routed) = route(ctx) else {
            roll_back(ctx, &snapshots);
            return Err(Stuck::Net);
        };
        for &blocker in blockers {
            let bbox = explore_bbox(ctx, blocker);
            if !self.complete_net(ctx, blocker, &bbox) {
                roll_back(ctx, &snapshots);
                return Err(Stuck::Blocker);
            }
        }
        Ok(routed)
    }

    /// Route a net that could not grow: take a detour if one exists, at any cost, otherwise rip
    /// up the nets on its shortest corridor that the scope allows and reroute them. On
    /// failure all state is rolled back and false returned.
    pub(super) fn scoped_ripup_route(
        &self,
        ctx: &mut Context,
        net: NetId,
        budget: &mut u32,
        negotiation: &mut NegotiationState,
    ) -> bool {
        if *budget == 0 {
            return false;
        }
        let Ok(Some(source_wire)) = resolve_source_wire(ctx, net) else {
            return false;
        };
        let tree = net_tree(ctx, net, source_wire);
        let Some(first_sink) = sink_wires(ctx, net)
            .into_iter()
            .find(|sink| !tree.contains(sink))
        else {
            return false;
        };

        let bbox = explore_bbox(ctx, net);
        let explore = self.query(net, &tree, first_sink, &bbox, Some(EXPLORE_VISIT_LIMIT));
        let (Some(shortest_path), _) = astar_explore_net(ctx, &explore, self.scope) else {
            return false;
        };
        let blockers = blockers_on(ctx, net, &shortest_path);
        if blockers.is_empty() {
            return false;
        }

        let path_cost = |ctx: &Context, path: &[PipId]| -> i64 {
            path.iter()
                .map(|&pip| i64::from(self.lookahead.pip_cost(ctx.chipdb(), pip)))
                .sum()
        };
        let min_cost = path_cost(ctx, &shortest_path);
        let detour_query = MazeQuery {
            bbox: None,
            visit_limit: Some(SCOPED_REROUTE_LIMIT),
            ..explore
        };
        if let Some(detour) = astar_grow_net(ctx, &detour_query) {
            let applied = self.complete_net(ctx, net, &bbox);
            log::info!(
                "  scoped_ripup: detour cost {} (min {min_cost}) accepted (applied={applied})",
                path_cost(ctx, &detour),
            );
            if applied {
                return true;
            }
        } else {
            log::info!(
                "  scoped_ripup: no detour at all (min_cost={min_cost} blockers={}), ripping up",
                blockers.len(),
            );
        }

        *budget -= 1;
        let route = |ctx: &mut Context| self.complete_net(ctx, net, &bbox).then_some(());
        let is_routed = self
            .displace(ctx, net, &blockers, negotiation, route)
            .is_ok();
        if is_routed {
            log::info!(
                "  scoped_ripup: routed net via {} blocker rip-ups (budget={budget} left)",
                blockers.len(),
            );
        }
        is_routed
    }
}
