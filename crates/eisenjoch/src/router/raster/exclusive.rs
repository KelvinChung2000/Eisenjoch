//! Exclusive-binding passes: every wire has at most one owner and plans bind as they apply.

use std::cmp::Reverse;

use rustc_hash::{FxHashMap, FxHashSet};

use super::census::{partial_summary, search_summary, Progress};
use super::corridor::{raster_corridor, CongestionMap};
use super::inloop::InloopSweep;
use super::ripup::{wide_bbox, Sweep, SCOPED_REROUTE_LIMIT};
use super::route_net::plan_net;
use super::{
    needs_routing, pin_wires, sink_wires, sort_by_distance, wire_distance, RasterRouterCfg,
    PROGRESS_EVERY_NETS,
};
use crate::chipdb::WireId;
use crate::common::{DelayT, PlaceStrength};
use crate::context::Context;
use crate::netlist::NetId;
use crate::router::negotiation::{NegotiationCfg, NegotiationState};
use crate::router::net::{
    apply_route_plan, device_box, is_global_net, net_const_value, net_fully_routed, net_tree,
    path_wires, resolve_source_wire, RoutePlan, SinkRoute,
};
use crate::router::scope::RouteScope;
use crate::router::search::lookahead::Lookahead;
use crate::router::search::query::{astar_grow_net, astar_route, MazeQuery};
use crate::router::validate::validate_nets;
use crate::router::{Congested, RouterError};

/// Rip-up attempts of the cleanup per router run, bounding mutual-blocker loops.
const MAX_RIPUP_ATTEMPTS_PER_RUN: u32 = 8;
const HIGH_FANOUT_MIN_USERS: usize = 20;
const PRESENT_COST_CAP: f64 = 8.0;
/// The in-loop reroute gets this multiple of the per-sink cap: with the
/// corridor just emptied, a success lands well under it.
const INLOOP_REROUTE_LIMIT_MULT: usize = 2;
const INLOOP_REROUTE_LIMIT_DEFAULT: usize = 100_000;
/// History added to every node of a failed cleanup sink's corridor, so later
/// iterations steer away from it.
const CORRIDOR_HISTORY_BUMP: f64 = 0.5;

fn is_const_net(ctx: &Context, net: NetId) -> bool {
    matches!(net_const_value(ctx, net), Ok(Some(_)))
}

/// Const nets first: their lookup is cheap and deterministic, so slow A*
/// elsewhere never starves them. Global nets next.
fn cleanup_priority(ctx: &Context, net: NetId) -> u8 {
    if is_const_net(ctx, net) {
        0
    } else if is_global_net(ctx, net) {
        1
    } else {
        2
    }
}

fn unfinished_nets(ctx: &Context, scope: &RouteScope) -> Vec<NetId> {
    let mut nets = scope.nets().to_vec();
    nets.retain(|&net| needs_routing(ctx, net));
    nets
}

/// Binds the free BEL-pin wires of `nets`, so no route can claim a node containing another
/// net's pin (adjacent BEL outputs can share one), and returns those it bound.
fn reserve_pins(ctx: &mut Context, nets: &[NetId]) -> Vec<(WireId, NetId)> {
    let mut conflicts = 0usize;
    let mut reserved = Vec::new();
    for (wire, net) in pin_wires(ctx, nets) {
        if let Some((owner, _)) = ctx.wire_binding(wire) {
            conflicts += usize::from(owner != net);
        } else {
            ctx.bind_wire(wire, net, PlaceStrength::Strong);
            reserved.push((wire, net));
        }
    }
    log::info!(
        "RasterRouter: pre-reserved {} BEL-pin wires ({conflicts} conflicts)",
        reserved.len(),
    );
    reserved
}

/// Frees the reserved wires that no routing tree took.
fn release_pins(ctx: &mut Context, reserved: &[(WireId, NetId)]) {
    for &(wire, net) in reserved {
        let reserved_still = ctx
            .wire_binding(wire)
            .is_some_and(|(owner, _)| owner == net);
        if reserved_still && !ctx.net(net).wires().contains_key(&wire) {
            ctx.unbind_wire(wire);
        }
    }
}

/// Routes the unfinished nets of `scope`. Also finishes the const, clock and leftover nets of the
/// over-use mode. `EISENJOCH_SKIP_PIN_RESERVE` leaves the pins unreserved, as a reservation binds
/// whole nodes and can block local routes in dense tiles.
pub(super) fn route_nets_exclusive(
    ctx: &mut Context,
    cfg: &RasterRouterCfg,
    scope: &RouteScope,
) -> Result<(), RouterError> {
    let reserved = if crate::env::flag("EISENJOCH_SKIP_PIN_RESERVE") {
        Vec::new()
    } else {
        reserve_pins(ctx, scope.nets())
    };
    let outcome = ExclusiveRun::new(ctx, cfg, scope).run(ctx);
    release_pins(ctx, &reserved);
    outcome?;
    validate_nets(ctx, scope.nets())
}

#[derive(Default)]
struct PassTally {
    routed: usize,
    apply_conflicts: usize,
    empty_plans: usize,
}

impl PassTally {
    fn failed(&self) -> usize {
        self.apply_conflicts + self.empty_plans
    }
}

#[derive(Default)]
struct CleanupTally {
    routed: usize,
    ripups: usize,
}

struct ExclusiveRun<'a> {
    cfg: &'a RasterRouterCfg,
    scope: &'a RouteScope,
    congestion: CongestionMap,
    negotiation: NegotiationState,
    lookahead: Lookahead,
    ripup_budget: u32,
    dead_ends: FxHashSet<(NetId, WireId)>,
}

impl<'a> ExclusiveRun<'a> {
    fn new(ctx: &Context, cfg: &'a RasterRouterCfg, scope: &'a RouteScope) -> Self {
        let (width, height) = (ctx.chipdb().width(), ctx.chipdb().height());
        log::info!(
            "RasterRouter: {} nets on {width}x{height}",
            scope.nets().len(),
        );
        Self {
            cfg,
            scope,
            congestion: CongestionMap::new(width, height, cfg.initial_cong_weight),
            negotiation: NegotiationState::new(NegotiationCfg::default()),
            lookahead: Lookahead::build(ctx),
            ripup_budget: MAX_RIPUP_ATTEMPTS_PER_RUN,
            dead_ends: FxHashSet::default(),
        }
    }

    fn run(mut self, ctx: &mut Context) -> Result<(), RouterError> {
        let mut best_routed = 0usize;
        for pass in 0..self.cfg.max_iterations {
            let nets = if pass == 0 {
                unfinished_nets(ctx, self.scope)
            } else {
                let Some(nets) = self.nets_to_retry(ctx, pass) else {
                    log::info!("RasterRouter: no wire congestion at pass {pass}, validating");
                    return Ok(());
                };
                self.age_congestion(ctx);
                nets
            };
            best_routed = best_routed.max(self.route_pass(ctx, pass, nets));
            if !unfinished_nets(ctx, self.scope).is_empty() {
                self.recover(ctx, pass);
            }
            if unfinished_nets(ctx, self.scope).is_empty() {
                log::info!("RasterRouter: all nets routed at pass {pass}");
                return Ok(());
            }
        }

        let congested = self.congestion.num_congested_tiles();
        log::info!(
            "RasterRouter: {} passes, best_routed={best_routed}, congested={congested}",
            self.cfg.max_iterations,
        );
        Err(RouterError::Congestion(
            self.cfg.max_iterations,
            Congested::Tiles(congested),
        ))
    }

    /// Rips up the congested nets and lists them with those that have no tree yet, or `None` when
    /// nothing is left to do. A partial tree and the tree of a sticky net stay for the cleanup to
    /// extend, since routing them from scratch tends to repeat the failure.
    fn nets_to_retry(&mut self, ctx: &mut Context, pass: usize) -> Option<Vec<NetId>> {
        let mut to_retry = self.negotiation.find_congested_nets(&ctx.design);
        to_retry.retain(|&net| self.scope.contains(net));
        let congested = to_retry.len();
        to_retry.retain(|&net| !self.negotiation.is_sticky(net));
        for &net in &to_retry {
            self.rip_up(ctx, net);
            self.negotiation.bump_rip_up(net);
        }
        let bumped = to_retry.len();
        let mut preserved_trees = congested - bumped;
        let mut ripped_partials = 0usize;
        for net in unfinished_nets(ctx, self.scope) {
            if self.scope.has_not_grown(ctx, net) {
                to_retry.push(net);
            } else if self.cfg.skip_cleanup {
                self.rip_up(ctx, net);
                ripped_partials += 1;
                to_retry.push(net);
            } else {
                preserved_trees += 1;
            }
        }
        if self.cfg.skip_cleanup {
            log::info!("  pass {pass} gate: {ripped_partials} partials ripped up");
        }
        log::info!(
            "  pass {pass} gate: bumped={bumped} sticky_skipped={preserved_trees} (threshold={})",
            self.negotiation.cfg.sticky_ripup_threshold,
        );
        to_retry.sort_unstable();
        to_retry.dedup();
        (!to_retry.is_empty() || preserved_trees > 0).then_some(to_retry)
    }

    /// Withdraws the usage of `net` before its rip-up, as its tree holds the wires it uses.
    fn rip_up(&mut self, ctx: &mut Context, net: NetId) {
        self.negotiation.remove_net_usage(&ctx.design, net);
        self.scope.rip_up(ctx, net);
    }

    fn age_congestion(&mut self, ctx: &Context) {
        self.congestion.update_history();
        self.congestion.weight *= self.cfg.cong_growth;
        self.congestion.reset_usage();
        for &net in self.scope.nets() {
            for wire in ctx.net(net).wires().keys() {
                self.congestion.add_usage(wire.tile());
            }
        }
    }

    /// Plans and binds `nets` one by one, highest fanout first, and returns how many it routed.
    /// Each plan sees the prior ones, as plans made in parallel race through the same nodes and
    /// most then fail to bind.
    fn route_pass(&mut self, ctx: &mut Context, pass: usize, mut nets: Vec<NetId>) -> usize {
        let fanout = |ctx: &Context, net: NetId| ctx.net(net).num_users();
        nets.sort_by_key(|&net| Reverse(fanout(ctx, net)));
        let (high_fanout, others) =
            nets.split_at(nets.partition_point(|&net| fanout(ctx, net) >= HIGH_FANOUT_MIN_USERS));
        if pass == 0 {
            let top5: Vec<usize> = nets.iter().take(5).map(|&net| fanout(ctx, net)).collect();
            log::info!("  priority top-5 (fanout): {top5:?}");
        }

        let mut tally = PassTally::default();
        for &net in high_fanout {
            self.route_net(ctx, net, &mut tally);
        }
        if pass == 0 && !high_fanout.is_empty() {
            log::info!(
                "  high-fanout: {}/{} routed sequentially",
                tally.routed,
                high_fanout.len(),
            );
        }
        let mut progress = Progress::new(self.cfg.verbose);
        for (done, &net) in (1..).zip(others) {
            self.route_net(ctx, net, &mut tally);
            if let Some(seconds) = progress.due(done % PROGRESS_EVERY_NETS == 0) {
                log::info!(
                    "  pass {pass} progress: {done}/{} lf nets, routed={}, failed={}, {seconds:.1}s, {:.2} nets/s  astar:{}",
                    others.len(),
                    tally.routed,
                    tally.failed(),
                    done as f64 / seconds,
                    search_summary(),
                );
            }
        }

        let negotiation = &mut self.negotiation;
        negotiation.update_usage(&ctx.design);
        negotiation.update_history();
        negotiation.present_cost =
            (negotiation.present_cost * negotiation.cfg.present_cost_growth).min(PRESENT_COST_CAP);

        let routed = tally.routed;
        log::info!(
            "RasterRouter pass {pass}: routed={routed}, failed={}, tile_cong={}, wire_cong={}, max_usage={:.0}, wl={routed}, cong_w={:.2}",
            tally.failed(),
            self.congestion.num_congested_tiles(),
            self.negotiation.count_congested_wires(),
            self.congestion.max_usage(),
            self.congestion.weight,
        );
        log::info!("  pass {pass} astar: {}", search_summary());
        log::info!(
            "  pass {pass} failmode: apply_conflicts={} empty_plans={}  astar:{}",
            tally.apply_conflicts,
            tally.empty_plans,
            search_summary(),
        );
        log::info!("  pass {pass} partials: {}", partial_summary());
        routed
    }

    /// Plans and binds one net. A net bound with sinks missing counts as routed.
    fn route_net(&mut self, ctx: &mut Context, net: NetId, tally: &mut PassTally) {
        let Some(plan) = plan_net(ctx, net, &self.congestion, self.cfg) else {
            tally.empty_plans += 1;
            return;
        };
        if apply_route_plan(ctx, &plan).is_err() {
            tally.apply_conflicts += 1;
            return;
        }
        for &pip in plan.sink_routes.iter().flat_map(|route| &route.pips) {
            self.congestion
                .add_usage(ctx.chipdb().pip_dst_wire(pip).tile());
        }
        tally.routed += 1;
    }

    /// Runs the in-loop rip-up and the cleanup that `cfg` selects over every unfinished net, so
    /// the sticky nets that the gate skipped get their missing sinks too. After an in-loop rip-up
    /// the cleanup takes the const and global nets only.
    fn recover(&mut self, ctx: &mut Context, pass: usize) {
        if self.cfg.inloop_ripup {
            let wire_penalty = self.history_penalty();
            let sweep = Sweep {
                scope: self.scope,
                wire_penalty: &wire_penalty,
                lookahead: &self.lookahead,
                reroute_limit: self
                    .cfg
                    .sink_visit_limit
                    .map_or(INLOOP_REROUTE_LIMIT_DEFAULT, |limit| {
                        limit * INLOOP_REROUTE_LIMIT_MULT
                    }),
            };
            InloopSweep::new(
                sweep,
                self.cfg.bbox_margin,
                &mut self.negotiation,
                &mut self.dead_ends,
            )
            .run(
                ctx,
                pass,
                &unfinished_nets(ctx, self.scope),
                self.cfg.verbose,
            );
        }

        let mut unfinished = unfinished_nets(ctx, self.scope);
        if self.cfg.skip_cleanup {
            let has_no_tree = |net: &&NetId| ctx.net(**net).wires().is_empty();
            let empty = unfinished.iter().filter(has_no_tree).count();
            log::info!(
                "  skip_cleanup: {} unrouted ({empty} empty, {} partial)",
                unfinished.len(),
                unfinished.len() - empty,
            );
            return;
        }
        if self.cfg.inloop_ripup {
            unfinished.retain(|&net| is_const_net(ctx, net) || is_global_net(ctx, net));
        }
        if !unfinished.is_empty() {
            self.clean_up(ctx, pass, unfinished);
        }
    }

    fn history_penalty(&self) -> FxHashMap<WireId, DelayT> {
        let multiplier = self.negotiation.cfg.history_cost_multiplier;
        self.negotiation
            .wire_history
            .iter()
            .map(|(&wire, &history)| (wire, (history * multiplier) as DelayT))
            .collect()
    }

    fn clean_up(&mut self, ctx: &mut Context, pass: usize, mut nets: Vec<NetId>) {
        nets.sort_by_key(|&net| cleanup_priority(ctx, net));
        let wire_penalty = self.history_penalty();
        log::info!(
            "RasterRouter: A* cleanup for {} failed nets (iter {pass})",
            nets.len(),
        );
        let mut tally = CleanupTally::default();
        let mut progress = Progress::new(self.cfg.verbose);
        for (done, &net) in nets.iter().enumerate() {
            if let Some(seconds) = progress.due(false) {
                log::info!(
                    "  cleanup progress: {done}/{} nets, routed={}, ripups={}, {seconds:.1}s, {:.2} nets/s",
                    nets.len(),
                    tally.routed,
                    tally.ripups,
                    done as f64 / seconds,
                );
            }
            self.clean_up_net(ctx, net, &wire_penalty, &mut tally);
        }
        log::info!(
            "  A* cleanup: +{} fully-routed, {} still partial/failed",
            tally.routed,
            unfinished_nets(ctx, self.scope).len(),
        );
    }

    /// Extends the tree of `net` to every sink it can reach. When other nets block it completely,
    /// rips the blockers up instead.
    fn clean_up_net(
        &mut self,
        ctx: &mut Context,
        net: NetId,
        wire_penalty: &FxHashMap<WireId, DelayT>,
        tally: &mut CleanupTally,
    ) {
        let Ok(Some(source_wire)) = resolve_source_wire(ctx, net) else {
            return;
        };
        let mut sinks = sink_wires(ctx, net);
        sort_by_distance(ctx.chipdb(), source_wire, &mut sinks);
        let is_global = is_global_net(ctx, net);
        let mut tree_wires = net_tree(ctx, net, source_wire);
        let mut sink_routes = Vec::new();
        for sink_wire in sinks {
            if tree_wires.contains(&sink_wire) {
                sink_routes.push(SinkRoute::held(sink_wire));
                continue;
            }
            let distance = wire_distance(ctx.chipdb(), source_wire, sink_wire);
            let bbox = if is_global {
                device_box(ctx)
            } else {
                wide_bbox(ctx, net, distance)
            };
            let query = MazeQuery {
                net,
                src_wires: &tree_wires,
                dst_wire: sink_wire,
                wire_penalty,
                bbox: Some(&bbox),
                lookahead: Some(&self.lookahead),
                visit_limit: self.cfg.cleanup_visit_limit,
            };
            if let Some(pips) = astar_grow_net(ctx, &query) {
                tree_wires.extend(path_wires(ctx.chipdb(), &pips));
                sink_routes.push(SinkRoute { sink_wire, pips });
            } else {
                trace_cleanup_failure(ctx, &query, distance);
                self.penalise_corridor(ctx, source_wire, sink_wire);
            }
        }

        let is_blocked = sink_routes.iter().all(|sink| sink.pips.is_empty())
            && self.scope.has_not_grown(ctx, net)
            && needs_routing(ctx, net);
        if is_blocked {
            let sweep = Sweep {
                scope: self.scope,
                wire_penalty,
                lookahead: &self.lookahead,
                reroute_limit: SCOPED_REROUTE_LIMIT,
            };
            if sweep.scoped_ripup_route(ctx, net, &mut self.ripup_budget, &mut self.negotiation) {
                tally.routed += 1;
                tally.ripups += 1;
                return;
            }
        }
        if sink_routes.is_empty() {
            return;
        }
        let plan = RoutePlan {
            net,
            source_wire,
            sink_routes,
        };
        if apply_route_plan(ctx, &plan).is_ok() && net_fully_routed(ctx, net) {
            tally.routed += 1;
        }
    }

    /// Adds history to each node of the corridor once, as a node crossing several
    /// corridor tiles is still one conductor.
    fn penalise_corridor(&mut self, ctx: &Context, source_wire: WireId, sink_wire: WireId) {
        let chipdb = ctx.chipdb();
        let (_, tiles) = raster_corridor(
            chipdb.tile_xy(source_wire.tile()),
            chipdb.tile_xy(sink_wire.tile()),
            &self.congestion,
            self.cfg.filter_radius,
        );
        let nodes: FxHashSet<WireId> = tiles
            .into_iter()
            .flat_map(|tile| {
                (0..chipdb.tile_type(tile).wires.get().len())
                    .map(move |index| chipdb.canonical_wire(WireId::new(tile, index as i32)))
            })
            .collect();
        for node in nodes {
            *self.negotiation.wire_history.entry(node).or_default() += CORRIDOR_HISTORY_BUMP;
        }
    }
}

/// With `EISENJOCH_RASTER_CLEANUP_TRACE` set, searches again from the tree and logs how that
/// search ended.
fn trace_cleanup_failure(ctx: &Context, query: &MazeQuery, distance: i32) {
    if !crate::env::flag("EISENJOCH_RASTER_CLEANUP_TRACE") {
        return;
    }
    let trace = astar_route(ctx, query).trace;
    let (x, y) = ctx.chipdb().tile_xy(query.dst_wire.tile());
    log::info!(
        "  cleanup_fail: net='{}' sink=({x},{y}) manhattan={distance} exit={:?} visits={} budget={} visited_wires={}",
        ctx.net(query.net).name(),
        trace.exit,
        trace.visit_count,
        trace.max_visits,
        trace.visited,
    );
}
