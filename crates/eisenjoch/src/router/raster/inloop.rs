//! In-loop rip-up: at the end of a pass, recover the missing sinks of the failed nets one by
//! one, displacing the nets that block each.

use rustc_hash::{FxHashMap, FxHashSet};

use super::census::Progress;
use super::ripup::{blockers_on, explore_bbox, net_span, Stuck, Sweep};
use super::{sink_wires, wire_distance};
use crate::chipdb::{PipId, WireId};
use crate::context::Context;
use crate::metrics::{compute_bbox, BoundingBox};
use crate::netlist::NetId;
use crate::router::negotiation::NegotiationState;
use crate::router::net::{
    apply_route_plan, net_fully_routed, net_tree, path_wires, resolve_source_wire, RoutePlan,
    SinkRoute,
};
use crate::router::search::astar::AStarExit;
use crate::router::search::query::{astar_explore_net, astar_grow_net, MazeQuery};

/// The budgets are far below the cleanup ones: the sweep visits every
/// failed net every pass rather than at most 8 per run.
const EXPLORE_LIMIT: usize = 200_000;
/// Explore budget for the wide-bbox retry after the tight explore drains;
/// the wide bbox holds millions of wires.
const WIDE_EXPLORE_LIMIT: usize = 1_000_000;
/// Sink attempts per net per sweep, bounding the cost of one very broken net.
const SINKS_PER_NET: usize = 4;
/// Wall budget per sweep in seconds, sized so a sweep never costs more than the pass it
/// augments. Unvisited nets carry to the next sweep.
const SWEEP_WALL_SECS: f64 = 600.0;
/// A corridor needing more movers than this is contested, not blocked;
/// surgical rip-up would cascade, so the attempt is skipped.
const MAX_BLOCKERS: usize = 8;
/// Never rip a victim whose reroute means replaying this many sinks; the
/// rollback cost of a late failure grows with victim fanout.
const MAX_FANOUT: usize = 64;
/// Per-victim rip count per sweep, capping two nets trading one corridor.
const RIPS_PER_VICTIM: u32 = 2;

const DEAD_SHORT_MAX: i32 = 20;
const DEAD_MID_MAX: i32 = 60;

/// Per-sweep counters. `capped_*` are explore budget misses, `dead_*` are
/// drained explores (cached for the run), `extend_fail` is the net's own
/// reroute failing, `victim_fail` a ripped blocker's.
#[derive(Default)]
struct Stats {
    attempted: usize,
    nets_recovered: usize,
    sinks_recovered: usize,
    ripups: usize,
    free_extends: usize,
    skip_dead_cache: usize,
    skip_fanout: usize,
    skip_too_many: usize,
    skip_ledger: usize,
    capped_tight: usize,
    capped_wide: usize,
    wide_found: usize,
    dead_short: usize,
    dead_mid: usize,
    dead_long: usize,
    extend_fail: usize,
    victim_fail: usize,
}

pub(super) struct InloopSweep<'a> {
    sweep: Sweep<'a>,
    /// Margin of the first explore of a sink.
    bbox_margin: i32,
    negotiation: &'a mut NegotiationState,
    /// Sinks whose wide explore drained. The graph it crosses is fixed for the run, so they
    /// stay out of reach.
    dead_ends: &'a mut FxHashSet<(NetId, WireId)>,
    rips: FxHashMap<NetId, u32>,
    stats: Stats,
}

impl<'a> InloopSweep<'a> {
    pub(super) fn new(
        sweep: Sweep<'a>,
        bbox_margin: i32,
        negotiation: &'a mut NegotiationState,
        dead_ends: &'a mut FxHashSet<(NetId, WireId)>,
    ) -> Self {
        Self {
            sweep,
            bbox_margin: bbox_margin.max(1),
            negotiation,
            dead_ends,
            rips: FxHashMap::default(),
            stats: Stats::default(),
        }
    }

    /// Visits `nets`, shortest span first so the wall budget goes where attempts are cheap.
    pub(super) fn run(mut self, ctx: &mut Context, pass: usize, nets: &[NetId], verbose: bool) {
        let mut targets: Vec<(i32, NetId)> =
            nets.iter().map(|&net| (net_span(ctx, net), net)).collect();
        targets.sort_unstable();
        let mut progress = Progress::new(verbose);
        let mut visited = 0usize;
        for &(_, net) in &targets {
            if progress.seconds() >= SWEEP_WALL_SECS {
                break;
            }
            if let Some(seconds) = progress.due(false) {
                log::info!(
                    "  inloop_ripup progress: {visited}/{} nets, nets_rec={}, sinks_rec={}, ripups={}, {seconds:.1}s",
                    targets.len(),
                    self.stats.nets_recovered,
                    self.stats.sinks_recovered,
                    self.stats.ripups,
                );
            }
            self.recover_net(ctx, net);
            visited += 1;
        }
        let stats = &self.stats;
        log::info!(
            "  inloop_ripup pass {pass}: visited={visited}/{} attempted={} nets_rec={} sinks_rec={} free_ext={} ripups={} {:.1}s skip[dead_cache={} fanout={} too_many={} ledger={}] explore[capped_tight={} wide_found={} capped_wide={} dead_short={} dead_mid={} dead_long={}] fail[extend={} victim={}]",
            targets.len(),
            stats.attempted,
            stats.nets_recovered,
            stats.sinks_recovered,
            stats.free_extends,
            stats.ripups,
            progress.seconds(),
            stats.skip_dead_cache,
            stats.skip_fanout,
            stats.skip_too_many,
            stats.skip_ledger,
            stats.capped_tight,
            stats.wide_found,
            stats.capped_wide,
            stats.dead_short,
            stats.dead_mid,
            stats.dead_long,
            stats.extend_fail,
            stats.victim_fail,
        );
    }

    /// Recovers the missing sinks of `net` independently: explore the corridor, rip the
    /// blockers, extend the existing tree to the sink, reroute the victims. Any failure restores
    /// the exact prior state, so a partial tree survives a failed try.
    fn recover_net(&mut self, ctx: &mut Context, net: NetId) {
        if ctx.net(net).num_users() > MAX_FANOUT {
            self.stats.skip_fanout += 1;
            return;
        }
        let Ok(Some(source_wire)) = resolve_source_wire(ctx, net) else {
            return;
        };
        let mut tree_wires = net_tree(ctx, net, source_wire);
        let mut missing = sink_wires(ctx, net);
        missing.retain(|sink| !tree_wires.contains(sink));
        missing.truncate(SINKS_PER_NET);
        let tight_bbox = compute_bbox(ctx, net, self.bbox_margin);
        let wide_bbox = explore_bbox(ctx, net);

        let sweep = self.sweep;
        for sink_wire in missing {
            if self.dead_ends.contains(&(net, sink_wire)) {
                self.stats.skip_dead_cache += 1;
                continue;
            }
            self.stats.attempted += 1;
            let tight = sweep.query(
                net,
                &tree_wires,
                sink_wire,
                &tight_bbox,
                Some(EXPLORE_LIMIT),
            );
            let Some((path, found_by)) = self.explore(ctx, tight, &wide_bbox, source_wire) else {
                continue;
            };
            let blockers = blockers_on(ctx, net, &path);
            if !self.may_rip(ctx, &blockers) {
                continue;
            }

            let extension = MazeQuery {
                visit_limit: Some(sweep.reroute_limit),
                ..found_by
            };
            let extend = |ctx: &mut Context| {
                let pips = astar_grow_net(ctx, &extension)?;
                let plan = RoutePlan {
                    net,
                    source_wire,
                    sink_routes: vec![SinkRoute { sink_wire, pips }],
                };
                apply_route_plan(ctx, &plan).ok().map(|()| plan)
            };
            let plan = match sweep.displace(ctx, net, &blockers, self.negotiation, extend) {
                Ok(plan) => plan,
                Err(Stuck::Net) => {
                    self.stats.extend_fail += 1;
                    continue;
                }
                Err(Stuck::Blocker) => {
                    self.stats.victim_fail += 1;
                    continue;
                }
            };
            for route in &plan.sink_routes {
                tree_wires.extend(path_wires(ctx.chipdb(), &route.pips));
            }
            self.stats.sinks_recovered += 1;
            self.stats.free_extends += usize::from(blockers.is_empty());
            self.stats.ripups += blockers.len();
        }
        self.stats.nets_recovered += usize::from(net_fully_routed(ctx, net));
    }

    /// The shortest path to the sink of `tight` and the query that found it. Only a drain, which proves the tight
    /// box empty rather than the budget short, retries once in `wide_bbox`. Draining there too is
    /// permanent, so the sink becomes a dead end.
    fn explore<'q>(
        &mut self,
        ctx: &Context,
        tight: MazeQuery<'q>,
        wide_bbox: &'q BoundingBox,
        source_wire: WireId,
    ) -> Option<(Vec<PipId>, MazeQuery<'q>)> {
        let scope = self.sweep.scope;
        match astar_explore_net(ctx, &tight, scope) {
            (Some(path), _) => return Some((path, tight)),
            (None, AStarExit::HeapDrained) => {}
            (None, exit) => {
                self.stats.capped_tight += usize::from(exit == AStarExit::VisitLimit);
                return None;
            }
        }
        let wide = MazeQuery {
            bbox: Some(wide_bbox),
            visit_limit: Some(WIDE_EXPLORE_LIMIT),
            ..tight
        };
        match astar_explore_net(ctx, &wide, scope) {
            (Some(path), _) => {
                self.stats.wide_found += 1;
                return Some((path, wide));
            }
            (None, AStarExit::HeapDrained) => {
                self.dead_ends.insert((tight.net, tight.dst_wire));
                let distance = wire_distance(ctx.chipdb(), source_wire, tight.dst_wire);
                let dead_ends = if distance <= DEAD_SHORT_MAX {
                    &mut self.stats.dead_short
                } else if distance <= DEAD_MID_MAX {
                    &mut self.stats.dead_mid
                } else {
                    &mut self.stats.dead_long
                };
                *dead_ends += 1;
            }
            (None, _) => self.stats.capped_wide += 1,
        }
        None
    }

    /// Whether the sweep may rip all of `blockers`, which it then counts against each of them.
    fn may_rip(&mut self, ctx: &Context, blockers: &[NetId]) -> bool {
        let rips = |net: &NetId| self.rips.get(net).copied().unwrap_or(0);
        if blockers.len() > MAX_BLOCKERS {
            self.stats.skip_too_many += 1;
        } else if blockers
            .iter()
            .any(|&net| ctx.net(net).num_users() > MAX_FANOUT)
        {
            self.stats.skip_fanout += 1;
        } else if blockers.iter().any(|net| rips(net) >= RIPS_PER_VICTIM) {
            self.stats.skip_ledger += 1;
        } else {
            for &net in blockers {
                *self.rips.entry(net).or_insert(0) += 1;
            }
            return true;
        }
        false
    }
}
