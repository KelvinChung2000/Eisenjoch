//! Scoped rip-up: free a stuck net by ripping up the few nets blocking its
//! shortest corridor, rerouting them, and rolling everything back on failure.

use crate::chipdb::WireId;
use crate::common::DelayT;
use crate::context::Context;
use crate::netlist::NetId;
use rustc_hash::{FxHashMap, FxHashSet};

use super::RasterRouterCfg;
use crate::router::net::{
    apply_route_plan, collect_sink_wires, resolve_source_wire, unroute_net, RoutePlan, SinkRoute,
};
use crate::router::net::{net_fully_routed, restore_net, snapshot_net, NetSnapshot};
use crate::router::search::astar::AStarExit;
use crate::router::search::query::{
    astar_route, astar_route_explore, astar_route_explore_exit, MazeQuery,
};

// ---------------------------------------------------------------------------
// Scoped rip-up negotiation
// ---------------------------------------------------------------------------
//
// When A* cleanup fails for a net whose routing tree is still empty, the
// failure mode is usually a blocked corridor: no legal path exists because
// every candidate path passes through wires claimed by other nets, and the
// binding-aware cost model correctly refuses to plan through them. Generic
// PathFinder-style negotiation does not help here — `wire_cong` is zero
// (nobody is double-using a wire), so the history-cost mechanism has no
// signal to amplify.
//
// Scoped rip-up resolves a stuck net by:
//   1. Computing `min_cost` = total pip-cost of the theoretical shortest
//      corridor (ignoring bindings). Used only as a diagnostic baseline.
//   2. Trying a binding-aware A* with extended visit budget — finds a free
//      detour through unbound wires if one exists.
//   3. If any detour exists, applying it. We accept slow detours: at this
//      stage of cleanup a routed-but-slow net beats an unrouted one, and
//      timing-driven rejection only makes sense when we have headroom to
//      chase a cleaner solution.
//   4. Only if NO detour exists at all, ripping up ALL foreign nets occupying
//      the min-cost corridor and re-routing.
//
// On any cascade failure during re-route the entire change rolls back so the
// graph state is preserved exactly as we found it.

/// Total rip-up attempts per `run()` invocation. Prevents pathological cases
/// (e.g. a mutual-blocker loop) from consuming unbounded time.
pub(super) const MAX_RIPUP_ATTEMPTS_PER_RUN: u32 = 8;

/// Visit budget for the exploratory (bindings-ignored) Dijkstra used to
/// identify blockers. With a bbox-restricted search the heap stays bounded
/// by the corridor area (not chip area), so even pure h=0 Dijkstra
/// terminates in a few million pops on the worst sv3 cases.
const EXPLORE_VISIT_LIMIT: usize = 10_000_000;

/// Lower bound on the explore A*'s bounding-box margin. The actual margin
/// is `max(this, manhattan_span * 3)` so a small net still has a wide
/// corridor for plausible detours and a long net gets headroom
/// proportional to its span. Distinct from the per-net routing bbox
/// margin (small, ~8) because exploration may detour through
/// neighbouring tiles to find ANY path.
pub(super) const EXPLORE_BBOX_MARGIN_MIN: i32 = 60;
pub(super) const EXPLORE_BBOX_SPAN_MULT: i32 = 3;

/// Visit budget for the binding-aware detour A* and post-rip-up reroute
/// of the net we're trying to recover. Weighted-A* heuristic prunes much
/// harder than Dijkstra, so this can be smaller than the explore budget
/// while still covering the worst observed cases. Keep above ~3M because
/// some sv3 SLICEM-D paths need a wide visit shell before the heuristic
/// can pull tight.
const SCOPED_RIPUP_RETRY_LIMIT: usize = 5_000_000;

/// Visit budget for each per-sink re-route after rip-up. The blockers that
/// were already routed must each find a new home through tiles where our
/// net now occupies the path they previously used, so this needs to be on
/// par with the post-rip-up reroute budget for our own net.
const RIPUP_REROUTE_LIMIT: usize = 5_000_000;

/// In-loop rip-up budgets. The cleanup-stage constants above assume ≤8
/// invocations per run; the in-loop sweep visits every failed net every
/// pass (tens of thousands on FPGA01), so each attempt must be orders of
/// magnitude cheaper and give up early rather than search exhaustively.
const INLOOP_EXPLORE_LIMIT: usize = 200_000;
/// Escalated explore budget when the tight-bbox explore *drains* (a proof
/// nothing exists at `bbox_margin`, not a budget miss): the retry widens to
/// the cleanup-proven `max(60, span*3)` margin, whose bbox holds millions of
/// wires, so the tight budget would misreport it as capped.
const INLOOP_WIDE_EXPLORE_LIMIT: usize = 1_000_000;
/// Sink attempts per net per sweep. Sinks recover independently now, so this
/// bounds the worst-case cost of one very broken net, not the recovery.
const INLOOP_SINKS_PER_NET: usize = 4;
/// Wall budget per sweep, sized to one retry pass. v1 spent 2059s to recover
/// 16 nets, 3.4x a pass for a quarter of its yield; the sweep must never
/// cost more than the pass it augments. Unvisited nets carry to next sweep.
pub(super) const INLOOP_SWEEP_WALL_SECS: u64 = 600;
/// A corridor needing more movers than this is contested, not blocked;
/// surgical rip-up would cascade, so the attempt is skipped.
const INLOOP_MAX_BLOCKERS: usize = 8;
/// Never rip a victim whose reroute means replaying this many sinks; the
/// rollback cost of a late failure grows with victim fanout.
const INLOOP_MAX_FANOUT: usize = 64;
/// Per-victim rip count per sweep. Two nets trading the same corridor
/// every pass is the oscillation that sank gate-level partial rip-up
/// (18511 partials rebuilt into 5229); the ledger caps the trade.
const INLOOP_RIPS_PER_VICTIM: u32 = 2;

/// Re-route an already-unbound net from scratch using the binding-aware
/// MazeCostModel. Returns true on success. On any failure (unroutable sink,
/// apply conflict), the caller is responsible for rolling back: this
/// function may partially apply before failing, so callers unroute the net
/// before restoring snapshots.
fn reroute_from_scratch(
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
    let sink_wires = collect_sink_wires(ctx, net);
    if sink_wires.is_empty() {
        return true; // no users to route — treat as trivially routed
    }

    let mut tree_wires: FxHashSet<WireId> = FxHashSet::default();
    tree_wires.insert(source_wire);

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
        match astar_route(ctx, &query) {
            Some(pips) => {
                for &pip in &pips {
                    tree_wires.insert(ctx.chipdb().pip_dst_wire(pip));
                }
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
                    "    reroute_from_scratch FAIL: net='{}' src=({},{}) sink=({},{}) bbox={}",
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

/// Attempt to route `net` by temporarily ripping up foreign nets that occupy
/// its theoretical shortest corridor. Returns true if the net is now routed.
///
/// Precondition: `net`'s routing tree is empty (normal A* cleanup has already
/// failed). On any failure, the full graph state is rolled back and this
/// function returns false.
pub(super) fn scoped_ripup_route(
    ctx: &mut Context,
    net: NetId,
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
    let sink_wires = collect_sink_wires(ctx, net);
    if sink_wires.is_empty() {
        return false;
    }

    let mut src_set: FxHashSet<WireId> = FxHashSet::default();
    src_set.insert(source_wire);

    // Step 1: theoretical-min path (ignore bindings). Establishes the timing
    // baseline (`min_cost`) and the full set of foreign nets occupying it.
    // Bounded to the net's BEL bounding box plus a margin scaled by the
    // net's manhattan span — without this, pure Dijkstra walks the entire
    // chip and the heap blows up before the sink can be reached. The margin
    // must comfortably exceed any plausible detour, so it scales with the
    // direct path length: a 1-tile net needs a tight corridor; a 100-tile
    // net may need to detour 100 tiles in either dimension.
    let first_sink = sink_wires[0];
    let bel_bbox_for_span = crate::metrics::compute_bbox(ctx, net, 0);
    let span = (bel_bbox_for_span.x1 - bel_bbox_for_span.x0)
        .max(bel_bbox_for_span.y1 - bel_bbox_for_span.y0)
        .max(0);
    let explore_margin = EXPLORE_BBOX_MARGIN_MIN.max(span * EXPLORE_BBOX_SPAN_MULT);
    let explore_bbox = crate::metrics::compute_bbox(ctx, net, explore_margin);
    let explore_query = MazeQuery {
        net,
        src_wires: &src_set,
        dst_wire: first_sink,
        wire_penalty,
        bbox: Some(&explore_bbox),
        lookahead: Some(lookahead),
        visit_limit: Some(EXPLORE_VISIT_LIMIT),
    };
    let explore_path = match astar_route_explore(ctx, &explore_query) {
        Some(p) => p,
        None => return false,
    };
    let min_cost: i64 = explore_path
        .iter()
        .map(|&p| lookahead.pip_cost(ctx.chipdb(), p) as i64)
        .sum();

    let mut blockers: FxHashSet<NetId> = FxHashSet::default();
    for &pip in &explore_path {
        // Binding is per node, so the node's one binding names its owner.
        let dst = ctx.chipdb().pip_dst_wire(pip);
        if let Some((owner, _)) = ctx.wire_binding(dst) {
            if owner != net {
                blockers.insert(owner);
            }
        }
    }
    if blockers.is_empty() {
        // Corridor already clear — normal A* should have succeeded but hit
        // some other limit; scoped rip-up can't help.
        return false;
    }

    // Step 2: try a binding-aware A* on the same first_sink with extended
    // visit budget. If it returns a path, every wire is unbound (binding
    // hard-block ensures that), so this is a true zero-blocker detour.
    let detour_query = MazeQuery {
        bbox: None,
        visit_limit: Some(SCOPED_RIPUP_RETRY_LIMIT),
        ..explore_query
    };
    let detour_path = astar_route(ctx, &detour_query);

    // Step 3: if any binding-aware detour exists, accept it regardless of cost.
    // A slow routed net beats an unrouted one — timing-driven rejection only
    // makes sense when we have headroom to chase a cleaner solution, and at
    // this point in cleanup we don't.
    if let Some(detour) = &detour_path {
        let detour_cost: i64 = detour
            .iter()
            .map(|&p| lookahead.pip_cost(ctx.chipdb(), p) as i64)
            .sum();
        // No rip-up here, so no budget consumed — just an alternate reroute.
        let ok = reroute_from_scratch(
            ctx,
            net,
            wire_penalty,
            lookahead,
            SCOPED_RIPUP_RETRY_LIMIT,
            Some(&explore_bbox),
        );
        eprintln!(
            "  scoped_ripup: detour cost {} (min {}) accepted (applied={})",
            detour_cost, min_cost, ok,
        );
        if ok {
            return true;
        }
        // reroute_from_scratch (which routes ALL sinks, not just first_sink)
        // couldn't apply it; fall through to rip-up.
    } else {
        eprintln!(
            "  scoped_ripup: no detour at all (min_cost={} blockers={}), ripping up",
            min_cost,
            blockers.len(),
        );
    }

    // Snapshot every blocker before unrouting. Order matters only for
    // restoration symmetry; a Vec<NetSnapshot> preserves insertion order.
    let blocker_list: Vec<NetId> = blockers.iter().copied().collect();
    let snapshots: Vec<NetSnapshot> = blocker_list.iter().map(|&b| snapshot_net(ctx, b)).collect();

    *budget -= 1;
    for &b in &blocker_list {
        unroute_net(ctx, b);
        neg_state.bump_rip_up(b);
    }

    // Retry our net with the corridor now free. Use the same
    // binding-aware route path as the normal cleanup loop.
    if !reroute_from_scratch(
        ctx,
        net,
        wire_penalty,
        lookahead,
        SCOPED_RIPUP_RETRY_LIMIT,
        Some(&explore_bbox),
    ) {
        // Our net still can't route — undo and restore blockers.
        unroute_net(ctx, net);
        for snap in &snapshots {
            if !restore_net(ctx, snap) {
                eprintln!(
                    "  scoped_ripup: CRITICAL restore failure for blocker net (idx={:?})",
                    snap.net
                );
            }
        }
        return false;
    }

    // Re-route each blocker. On any failure, fully roll back.
    for (i, &b) in blocker_list.iter().enumerate() {
        // Blocker reroute uses the blocker's own bbox, not ours — they may
        // need to find a path through entirely different tiles now that our
        // net occupies their previous corridor. Margin scales with span the
        // same way explore does, so a long blocker still has room to detour.
        let blocker_span_bbox = crate::metrics::compute_bbox(ctx, b, 0);
        let blocker_span = (blocker_span_bbox.x1 - blocker_span_bbox.x0)
            .max(blocker_span_bbox.y1 - blocker_span_bbox.y0)
            .max(0);
        let blocker_margin = EXPLORE_BBOX_MARGIN_MIN.max(blocker_span * EXPLORE_BBOX_SPAN_MULT);
        let blocker_bbox = crate::metrics::compute_bbox(ctx, b, blocker_margin);
        if !reroute_from_scratch(
            ctx,
            b,
            wire_penalty,
            lookahead,
            RIPUP_REROUTE_LIMIT,
            Some(&blocker_bbox),
        ) {
            // Undo blocker partial re-route (reroute_from_scratch is
            // atomic-on-failure so no bindings should exist, but defend
            // against node-equiv leaks anyway), undo our net, then undo
            // any blockers we already successfully re-routed earlier in
            // the loop, then restore every original snapshot.
            unroute_net(ctx, b);
            unroute_net(ctx, net);
            for snap in &snapshots[..i] {
                unroute_net(ctx, snap.net);
            }
            for snap in &snapshots {
                if !restore_net(ctx, snap) {
                    eprintln!(
                        "  scoped_ripup: CRITICAL restore failure for blocker net (idx={:?})",
                        snap.net
                    );
                }
            }
            return false;
        }
    }

    eprintln!(
        "  scoped_ripup: routed net via {} blocker rip-ups (budget={} left)",
        blocker_list.len(),
        *budget
    );
    true
}

/// Per-sweep skip and outcome counters, printed once per pass so a sweep
/// that recovers nothing still says which guard rejected its attempts. The
/// explore exits split budget misses (`capped_*`) from infeasibility proofs
/// (`dead_*`, cached for the rest of the run), and the two reroute failure
/// modes are separated because they point at different fixes: `extend_fail`
/// at the retry budget or cost model, `victim_fail` at the victim bboxes.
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
    pub(super) cfg: &'a RasterRouterCfg,
    pub(super) wire_penalty: &'a FxHashMap<WireId, DelayT>,
    pub(super) lookahead: &'a crate::router::search::lookahead::Lookahead,
    pub(super) reroute_limit: usize,
}

/// One in-loop recovery pass over a net's missing sinks.
///
/// Sinks recover independently: each attempt explores unbound for a corridor,
/// names the blockers on it, rips only the blockers, *extends* the net's
/// existing tree to the sink (never rebuilding sinks that already routed —
/// v1's all-or-nothing reroute rolled back a freed corridor whenever any
/// other sink still failed, 1647 of 1663 attempts), then reroutes each victim.
/// Any failure rolls the net and the victims back to their exact prior state,
/// so a partial tree survives every failed attempt.
///
/// The explore runs at the routing margin first; if it *drains* — an
/// infeasibility proof for that bbox, not a budget miss — it escalates once
/// to the cleanup-proven `max(60, span*3)` margin. Draining there too is
/// permanent for the run (the unbound graph and placement are fixed), so the
/// `(net, sink)` lands in `dead_ends` and is never explored again.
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
    let sink_wires = collect_sink_wires(ctx, net);
    if sink_wires.is_empty() {
        return false;
    }

    let mut tree_wires: FxHashSet<WireId> = ctx.net(net).wires().keys().copied().collect();
    tree_wires.insert(source_wire);

    let missing: Vec<WireId> = sink_wires
        .iter()
        .copied()
        .filter(|s| !tree_wires.contains(s))
        .collect();

    let tight_bbox = crate::metrics::compute_bbox(ctx, net, cfg.bbox_margin.max(1));
    let bel_bbox = crate::metrics::compute_bbox(ctx, net, 0);
    let span = (bel_bbox.x1 - bel_bbox.x0)
        .max(bel_bbox.y1 - bel_bbox.y0)
        .max(0);
    let wide_margin = EXPLORE_BBOX_MARGIN_MIN.max(span * EXPLORE_BBOX_SPAN_MULT);
    let wide_bbox = crate::metrics::compute_bbox(ctx, net, wide_margin);

    for &sink in missing.iter().take(INLOOP_SINKS_PER_NET) {
        if dead_ends.contains(&(net, sink)) {
            stats.skip_dead_cache += 1;
            continue;
        }
        stats.attempted += 1;

        // Tight explore first: cheap, and its corridor is one the extension
        // can actually use. Escalate only on a drain, which proves the tight
        // bbox empty rather than the budget short.
        let tight_query = MazeQuery {
            net,
            src_wires: &tree_wires,
            dst_wire: sink,
            wire_penalty,
            bbox: Some(&tight_bbox),
            lookahead: Some(lookahead),
            visit_limit: Some(INLOOP_EXPLORE_LIMIT),
        };
        let (mut explore_path, exit) = astar_route_explore_exit(ctx, &tight_query);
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
                    let (wide_path, wide_exit) = astar_route_explore_exit(ctx, &wide_query);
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
                            if dist <= 20 {
                                stats.dead_short += 1;
                            } else if dist <= 60 {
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

        let mut blockers: FxHashSet<NetId> = FxHashSet::default();
        for &pip in &explore_path {
            let dst = ctx.chipdb().pip_dst_wire(pip);
            if let Some((owner, _)) = ctx.wire_binding(dst) {
                if owner != net {
                    blockers.insert(owner);
                }
            }
        }

        let mut blocker_list: Vec<NetId> = blockers.into_iter().collect();
        blocker_list.sort_unstable();
        if blocker_list.len() > INLOOP_MAX_BLOCKERS {
            stats.skip_too_many += 1;
            continue;
        }
        if blocker_list
            .iter()
            .any(|&b| ctx.net(b).num_users() > INLOOP_MAX_FANOUT)
        {
            stats.skip_fanout += 1;
            continue;
        }
        if blocker_list
            .iter()
            .any(|&b| victim_ledger.get(&b).copied().unwrap_or(0) >= INLOOP_RIPS_PER_VICTIM)
        {
            stats.skip_ledger += 1;
            continue;
        }

        // Own snapshot taken before the extension so a victim-reroute failure
        // can restore the pre-extension tree exactly.
        let own_snapshot = snapshot_net(ctx, net);
        let snapshots: Vec<NetSnapshot> =
            blocker_list.iter().map(|&b| snapshot_net(ctx, b)).collect();
        for &b in &blocker_list {
            unroute_net(ctx, b);
            *victim_ledger.entry(b).or_insert(0) += 1;
            neg_state.bump_rip_up(b);
        }

        // Extension binds nothing until apply_route_plan, and that call is
        // atomic, so the only state to restore on failure is the victims'.
        let extension_query = MazeQuery {
            bbox: Some(attempt_bbox),
            visit_limit: Some(reroute_limit),
            ..tight_query
        };
        let extension = astar_route(ctx, &extension_query).and_then(|pips| {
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
                for snap in &snapshots {
                    if !restore_net(ctx, snap) {
                        eprintln!(
                            "  inloop_ripup: CRITICAL restore failure for victim {:?}",
                            snap.net
                        );
                    }
                }
                stats.extend_fail += 1;
                continue;
            }
        };

        let mut victims_ok = true;
        for (i, &b) in blocker_list.iter().enumerate() {
            let vb_span_bbox = crate::metrics::compute_bbox(ctx, b, 0);
            let vb_span = (vb_span_bbox.x1 - vb_span_bbox.x0)
                .max(vb_span_bbox.y1 - vb_span_bbox.y0)
                .max(0);
            let vb_margin = EXPLORE_BBOX_MARGIN_MIN.max(vb_span * EXPLORE_BBOX_SPAN_MULT);
            let victim_bbox = crate::metrics::compute_bbox(ctx, b, vb_margin);
            if !reroute_from_scratch(
                ctx,
                b,
                wire_penalty,
                lookahead,
                reroute_limit,
                Some(&victim_bbox),
            ) {
                // Roll back: the failed victim, our extension, the victims
                // already rerouted, then restore every snapshot.
                unroute_net(ctx, b);
                unroute_net(ctx, net);
                for snap in &snapshots[..i] {
                    unroute_net(ctx, snap.net);
                }
                if !restore_net(ctx, &own_snapshot) {
                    eprintln!(
                        "  inloop_ripup: CRITICAL restore failure for own net {:?}",
                        net
                    );
                }
                for snap in &snapshots {
                    if !restore_net(ctx, snap) {
                        eprintln!(
                            "  inloop_ripup: CRITICAL restore failure for victim {:?}",
                            snap.net
                        );
                    }
                }
                stats.victim_fail += 1;
                victims_ok = false;
                break;
            }
        }
        if !victims_ok {
            continue;
        }

        // Sink landed: fold its corridor into the tree for the next sink.
        for sr in &plan.sink_routes {
            for &pip in &sr.pips {
                tree_wires.insert(ctx.chipdb().pip_dst_wire(pip));
            }
            tree_wires.insert(sr.sink_wire);
        }
        stats.sinks_recovered += 1;
        if blocker_list.is_empty() {
            stats.free_extends += 1;
        }
        stats.ripups += blocker_list.len();
    }

    let fully = net_fully_routed(ctx, net);
    if fully {
        stats.nets_recovered += 1;
    }
    fully
}
