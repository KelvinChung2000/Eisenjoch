//! Scoped rip-up: free a stuck net by ripping up the few nets blocking its
//! shortest corridor, rerouting them, and rolling everything back on failure.

use crate::chipdb::{PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::netlist::NetId;
use rustc_hash::{FxHashMap, FxHashSet};

use super::RasterRouterCfg;
use crate::router::net::{
    apply_route_plan, collect_sink_wires, net_tree, path_wires, resolve_source_wire, unroute_net,
    RoutePlan, SinkRoute,
};
use crate::router::net::{net_fully_routed, restore_net, snapshot_net, NetSnapshot};
use crate::router::scope::RouteScope;
use crate::router::search::astar::AStarExit;
use crate::router::search::query::{astar_explore_net, astar_grow_net, MazeQuery};

/// Rip-up attempts per router run, bounding mutual-blocker loops.
pub(super) const MAX_RIPUP_ATTEMPTS_PER_RUN: u32 = 8;

/// Visit budget for the bindings-ignored explore that names blockers; the
/// bbox keeps its heap bounded by corridor area, not chip area.
const EXPLORE_VISIT_LIMIT: usize = 10_000_000;

/// Explore bbox margin is `max(EXPLORE_BBOX_MARGIN_MIN, span *
/// EXPLORE_BBOX_SPAN_MULT)`: wide for short nets, proportional for long ones.
pub(super) const EXPLORE_BBOX_MARGIN_MIN: i32 = 60;
pub(super) const EXPLORE_BBOX_SPAN_MULT: i32 = 3;

const DEAD_SHORT_MAX: i32 = 20;
const DEAD_MID_MAX: i32 = 60;

/// Visit budget for the stuck net's detour and post-rip-up reroute. Smaller
/// than the explore budget since the heuristic prunes; some paths need ~3M
/// pops before it pulls tight.
const SCOPED_RIPUP_RETRY_LIMIT: usize = 5_000_000;

/// Visit budget for rerouting each ripped blocker, which must detour around
/// the corridor it just lost.
const RIPUP_REROUTE_LIMIT: usize = 5_000_000;

/// In-loop budgets are far below the cleanup ones: the sweep visits every
/// failed net every pass rather than at most 8 per run.
const INLOOP_EXPLORE_LIMIT: usize = 200_000;
/// Explore budget for the wide-bbox retry after the tight explore drains;
/// the wide bbox holds millions of wires.
const INLOOP_WIDE_EXPLORE_LIMIT: usize = 1_000_000;
/// Sink attempts per net per sweep, bounding the cost of one very broken net.
const INLOOP_SINKS_PER_NET: usize = 4;
/// Wall budget per sweep, sized so a sweep never costs more than the pass it
/// augments. Unvisited nets carry to the next sweep.
pub(super) const INLOOP_SWEEP_WALL_SECS: u64 = 600;
/// A corridor needing more movers than this is contested, not blocked;
/// surgical rip-up would cascade, so the attempt is skipped.
const INLOOP_MAX_BLOCKERS: usize = 8;
/// Never rip a victim whose reroute means replaying this many sinks; the
/// rollback cost of a late failure grows with victim fanout.
const INLOOP_MAX_FANOUT: usize = 64;
/// Per-victim rip count per sweep, capping two nets trading one corridor.
const INLOOP_RIPS_PER_VICTIM: u32 = 2;

/// The larger side of the net's BEL bounding box, in tiles.
pub(super) fn net_span(ctx: &Context, net: NetId) -> i32 {
    let bel_bbox = crate::metrics::compute_bbox(ctx, net, 0);
    (bel_bbox.x1 - bel_bbox.x0)
        .max(bel_bbox.y1 - bel_bbox.y0)
        .max(0)
}

pub(super) fn explore_bbox(ctx: &Context, net: NetId) -> crate::metrics::BoundingBox {
    let margin = EXPLORE_BBOX_MARGIN_MIN.max(net_span(ctx, net) * EXPLORE_BBOX_SPAN_MULT);
    crate::metrics::compute_bbox(ctx, net, margin)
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
fn blockers_on(ctx: &Context, net: NetId, path: &[PipId]) -> Vec<NetId> {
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

/// Route every missing sink of `net` from the wires it holds, with the binding-aware cost
/// model. Binds nothing when it returns false.
fn complete_net(
    ctx: &mut Context,
    net: NetId,
    wire_penalty: &FxHashMap<WireId, DelayT>,
    lookahead: &crate::router::search::lookahead::Lookahead,
    visit_limit: usize,
    bbox: Option<&crate::metrics::BoundingBox>,
) -> bool {
    let source_wire = match resolve_source_wire(ctx, net) {
        Ok(Some(w)) => w,
        _ => return false,
    };
    let sink_wires =
        collect_sink_wires(ctx, net).expect("RasterRouter::route_scope checked every sink wire");
    if sink_wires.is_empty() {
        return true;
    }

    let mut tree_wires = net_tree(ctx, net, source_wire);

    let mut sink_routes = Vec::new();
    for &sink_wire in &sink_wires {
        if tree_wires.contains(&sink_wire) {
            sink_routes.push(SinkRoute {
                sink_wire,
                pips: vec![],
            });
            continue;
        }
        let query = MazeQuery {
            net,
            src_wires: &tree_wires,
            dst_wire: sink_wire,
            wire_penalty,
            bbox,
            lookahead: Some(lookahead),
            visit_limit: Some(visit_limit),
        };
        match astar_grow_net(ctx, &query) {
            Some(pips) => {
                tree_wires.extend(path_wires(ctx.chipdb(), &pips));
                sink_routes.push(SinkRoute { sink_wire, pips });
            }
            None => {
                let net_name = ctx.name_of(ctx.net(net).name_id()).to_owned();
                let (sxt, syt) = ctx.chipdb().tile_xy(sink_wire.tile());
                let (srx, sry) = ctx.chipdb().tile_xy(source_wire.tile());
                let bbox_str = bbox
                    .map(|b| format!("[{},{}]x[{},{}]", b.x0, b.x1, b.y0, b.y1))
                    .unwrap_or_else(|| "none".to_string());
                eprintln!(
                    "    complete_net FAIL: net='{}' src=({},{}) sink=({},{}) bbox={}",
                    net_name, srx, sry, sxt, syt, bbox_str,
                );
                return false;
            }
        }
    }

    let plan = RoutePlan {
        net,
        source_wire,
        sink_routes,
    };
    apply_route_plan(ctx, &plan).is_ok()
}

/// Route a net that could not grow: take a detour if one exists, otherwise rip up
/// the nets on its shortest corridor that `scope` allows and reroute them. On
/// failure all state is rolled back and false returned.
pub(super) fn scoped_ripup_route(
    ctx: &mut Context,
    net: NetId,
    scope: &RouteScope,
    wire_penalty: &FxHashMap<WireId, DelayT>,
    lookahead: &crate::router::search::lookahead::Lookahead,
    budget: &mut u32,
    neg_state: &mut crate::router::negotiation::NegotiationState,
) -> bool {
    if *budget == 0 {
        return false;
    }

    let source_wire = match resolve_source_wire(ctx, net) {
        Ok(Some(w)) => w,
        _ => return false,
    };
    let sink_wires =
        collect_sink_wires(ctx, net).expect("RasterRouter::route_scope checked every sink wire");
    let src_set = net_tree(ctx, net, source_wire);
    let Some(&first_sink) = sink_wires.iter().find(|sink| !src_set.contains(sink)) else {
        return false;
    };

    // The bbox keeps the explore heap from spanning the whole chip.
    let net_explore_bbox = explore_bbox(ctx, net);
    let explore_query = MazeQuery {
        net,
        src_wires: &src_set,
        dst_wire: first_sink,
        wire_penalty,
        bbox: Some(&net_explore_bbox),
        lookahead: Some(lookahead),
        visit_limit: Some(EXPLORE_VISIT_LIMIT),
    };
    let (Some(explore_path), _) = astar_explore_net(ctx, &explore_query, scope) else {
        return false;
    };
    let unbound_path_cost: i64 = explore_path
        .iter()
        .map(|&p| lookahead.pip_cost(ctx.chipdb(), p) as i64)
        .sum();

    let blockers = blockers_on(ctx, net, &explore_path);
    if blockers.is_empty() {
        // Corridor already clear: the failure was some other limit.
        return false;
    }

    // Binding-aware search hard-blocks foreign wires, so any path it finds
    // is a zero-blocker detour.
    let detour_query = MazeQuery {
        bbox: None,
        visit_limit: Some(SCOPED_RIPUP_RETRY_LIMIT),
        ..explore_query
    };
    let detour_path = astar_grow_net(ctx, &detour_query);

    // Accept any detour regardless of cost: routed-but-slow beats unrouted.
    if let Some(detour) = &detour_path {
        let detour_cost: i64 = detour
            .iter()
            .map(|&p| lookahead.pip_cost(ctx.chipdb(), p) as i64)
            .sum();
        let detour_applied = complete_net(
            ctx,
            net,
            wire_penalty,
            lookahead,
            SCOPED_RIPUP_RETRY_LIMIT,
            Some(&net_explore_bbox),
        );
        eprintln!(
            "  scoped_ripup: detour cost {} (min {}) accepted (applied={})",
            detour_cost, unbound_path_cost, detour_applied,
        );
        if detour_applied {
            return true;
        }
        // Routing all sinks failed even though first_sink had a detour.
    } else {
        eprintln!(
            "  scoped_ripup: no detour at all (min_cost={} blockers={}), ripping up",
            unbound_path_cost,
            blockers.len(),
        );
    }

    let snapshots: Vec<NetSnapshot> = std::iter::once(&net)
        .chain(&blockers)
        .map(|&n| snapshot_net(ctx, n))
        .collect();

    *budget -= 1;
    for &b in &blockers {
        scope.rip_up(ctx, b);
        neg_state.bump_rip_up(b);
    }

    if !complete_net(
        ctx,
        net,
        wire_penalty,
        lookahead,
        SCOPED_RIPUP_RETRY_LIMIT,
        Some(&net_explore_bbox),
    ) {
        roll_back(ctx, &snapshots);
        return false;
    }

    for &b in &blockers {
        // The blocker's own wide bbox: it may have to detour well away from us.
        let blocker_bbox = explore_bbox(ctx, b);
        if !complete_net(
            ctx,
            b,
            wire_penalty,
            lookahead,
            RIPUP_REROUTE_LIMIT,
            Some(&blocker_bbox),
        ) {
            roll_back(ctx, &snapshots);
            return false;
        }
    }

    eprintln!(
        "  scoped_ripup: routed net via {} blocker rip-ups (budget={} left)",
        blockers.len(),
        *budget
    );
    true
}

/// Per-sweep counters. `capped_*` are explore budget misses, `dead_*` are
/// drained explores (cached for the run), `extend_fail` is the net's own
/// reroute failing, `victim_fail` a ripped blocker's.
#[derive(Default)]
pub(super) struct InloopStats {
    pub(super) attempted: usize,
    pub(super) nets_recovered: usize,
    pub(super) sinks_recovered: usize,
    pub(super) ripups: usize,
    pub(super) free_extends: usize,
    pub(super) skip_dead_cache: usize,
    pub(super) skip_fanout: usize,
    pub(super) skip_too_many: usize,
    pub(super) skip_ledger: usize,
    pub(super) capped_tight: usize,
    pub(super) capped_wide: usize,
    pub(super) wide_found: usize,
    pub(super) dead_short: usize,
    pub(super) dead_mid: usize,
    pub(super) dead_long: usize,
    pub(super) extend_fail: usize,
    pub(super) victim_fail: usize,
}

pub(super) struct InloopSweep<'a> {
    pub(super) scope: &'a RouteScope,
    pub(super) cfg: &'a RasterRouterCfg,
    pub(super) wire_penalty: &'a FxHashMap<WireId, DelayT>,
    pub(super) lookahead: &'a crate::router::search::lookahead::Lookahead,
    pub(super) reroute_limit: usize,
}

/// One in-loop recovery pass over a net's missing sinks. Each sink is
/// recovered independently: explore the corridor, rip the blockers, extend the
/// existing tree to the sink, reroute the victims; any failure restores the
/// exact prior state. An explore that drains at the routing margin retries
/// once at the wide margin; draining there too is permanent, so the
/// `(net, sink)` goes into `dead_ends`.
pub(super) fn inloop_ripup_net(
    ctx: &mut Context,
    net: NetId,
    sweep: &InloopSweep,
    neg_state: &mut crate::router::negotiation::NegotiationState,
    victim_ledger: &mut FxHashMap<NetId, u32>,
    dead_ends: &mut FxHashSet<(NetId, WireId)>,
    stats: &mut InloopStats,
) -> bool {
    let &InloopSweep {
        scope,
        cfg,
        wire_penalty,
        lookahead,
        reroute_limit,
    } = sweep;
    if ctx.net(net).num_users() > INLOOP_MAX_FANOUT {
        stats.skip_fanout += 1;
        return false;
    }
    let source_wire = match resolve_source_wire(ctx, net) {
        Ok(Some(w)) => w,
        _ => return false,
    };
    let sink_wires =
        collect_sink_wires(ctx, net).expect("RasterRouter::route_scope checked every sink wire");
    if sink_wires.is_empty() {
        return false;
    }

    let mut tree_wires = net_tree(ctx, net, source_wire);

    let missing: Vec<WireId> = sink_wires
        .iter()
        .copied()
        .filter(|s| !tree_wires.contains(s))
        .collect();

    let tight_bbox = crate::metrics::compute_bbox(ctx, net, cfg.bbox_margin.max(1));
    let wide_bbox = explore_bbox(ctx, net);

    for &sink in missing.iter().take(INLOOP_SINKS_PER_NET) {
        if dead_ends.contains(&(net, sink)) {
            stats.skip_dead_cache += 1;
            continue;
        }
        stats.attempted += 1;

        // Escalate only on a drain, which proves the tight bbox empty rather
        // than the budget short.
        let tight_query = MazeQuery {
            net,
            src_wires: &tree_wires,
            dst_wire: sink,
            wire_penalty,
            bbox: Some(&tight_bbox),
            lookahead: Some(lookahead),
            visit_limit: Some(INLOOP_EXPLORE_LIMIT),
        };
        let (mut explore_path, exit) = astar_explore_net(ctx, &tight_query, scope);
        let mut attempt_bbox = &tight_bbox;
        if explore_path.is_none() {
            match exit {
                AStarExit::VisitLimit => {
                    stats.capped_tight += 1;
                    continue;
                }
                AStarExit::HeapDrained => {
                    let wide_query = MazeQuery {
                        bbox: Some(&wide_bbox),
                        visit_limit: Some(INLOOP_WIDE_EXPLORE_LIMIT),
                        ..tight_query
                    };
                    let (wide_path, wide_exit) = astar_explore_net(ctx, &wide_query, scope);
                    match (wide_path, wide_exit) {
                        (Some(p), _) => {
                            stats.wide_found += 1;
                            explore_path = Some(p);
                            attempt_bbox = &wide_bbox;
                        }
                        (None, AStarExit::HeapDrained) => {
                            dead_ends.insert((net, sink));
                            let (sx, sy) = ctx.chipdb().tile_xy(source_wire.tile());
                            let (tx, ty) = ctx.chipdb().tile_xy(sink.tile());
                            let dist = (tx - sx).abs() + (ty - sy).abs();
                            if dist <= DEAD_SHORT_MAX {
                                stats.dead_short += 1;
                            } else if dist <= DEAD_MID_MAX {
                                stats.dead_mid += 1;
                            } else {
                                stats.dead_long += 1;
                            }
                            continue;
                        }
                        (None, _) => {
                            stats.capped_wide += 1;
                            continue;
                        }
                    }
                }
                AStarExit::Reached => continue,
            }
        }
        let explore_path = explore_path.unwrap();

        let blockers = blockers_on(ctx, net, &explore_path);
        if blockers.len() > INLOOP_MAX_BLOCKERS {
            stats.skip_too_many += 1;
            continue;
        }
        if blockers
            .iter()
            .any(|&b| ctx.net(b).num_users() > INLOOP_MAX_FANOUT)
        {
            stats.skip_fanout += 1;
            continue;
        }
        if blockers
            .iter()
            .any(|&b| victim_ledger.get(&b).copied().unwrap_or(0) >= INLOOP_RIPS_PER_VICTIM)
        {
            stats.skip_ledger += 1;
            continue;
        }

        let snapshots: Vec<NetSnapshot> = std::iter::once(&net)
            .chain(&blockers)
            .map(|&n| snapshot_net(ctx, n))
            .collect();
        for &b in &blockers {
            scope.rip_up(ctx, b);
            *victim_ledger.entry(b).or_insert(0) += 1;
            neg_state.bump_rip_up(b);
        }

        let extension_query = MazeQuery {
            bbox: Some(attempt_bbox),
            visit_limit: Some(reroute_limit),
            ..tight_query
        };
        let extension = astar_grow_net(ctx, &extension_query).and_then(|pips| {
            let plan = RoutePlan {
                net,
                source_wire,
                sink_routes: vec![SinkRoute {
                    sink_wire: sink,
                    pips,
                }],
            };
            apply_route_plan(ctx, &plan).ok().map(|()| plan)
        });
        let plan = match extension {
            Some(p) => p,
            None => {
                roll_back(ctx, &snapshots);
                stats.extend_fail += 1;
                continue;
            }
        };

        let mut victims_ok = true;
        for &b in &blockers {
            let victim_bbox = explore_bbox(ctx, b);
            if !complete_net(
                ctx,
                b,
                wire_penalty,
                lookahead,
                reroute_limit,
                Some(&victim_bbox),
            ) {
                roll_back(ctx, &snapshots);
                stats.victim_fail += 1;
                victims_ok = false;
                break;
            }
        }
        if !victims_ok {
            continue;
        }

        for sr in &plan.sink_routes {
            tree_wires.extend(path_wires(ctx.chipdb(), &sr.pips));
        }
        stats.sinks_recovered += 1;
        if blockers.is_empty() {
            stats.free_extends += 1;
        }
        stats.ripups += blockers.len();
    }

    let fully = net_fully_routed(ctx, net);
    if fully {
        stats.nets_recovered += 1;
    }
    fully
}
