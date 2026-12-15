//! Raster router: per-sink A* steered by Gupta-Sproull tile corridors,
//! iterated with congestion feedback, rip-up and an A* cleanup stage.

mod corridor;
mod overuse;
mod ripup;
mod route_net;
mod segment;

use crate::chipdb::WireId;
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use rustc_hash::{FxHashMap, FxHashSet};

use super::net::{
    apply_route_plan, collect_sink_wires, is_global_net, net_const_value, net_fully_routed,
    net_tree, path_wires, resolve_source_wire, RoutePlan, SinkRoute,
};
use super::scope::RouteScope;
use super::search::astar::AStarExit;
use super::search::query::{astar_grow_net, astar_route_with_trace, MazeQuery};
use super::validate::validate_nets;
use super::{Congested, RouterError};
use corridor::{raster_corridor, CongestionMap};
use overuse::route_nets_overuse;
use ripup::{
    inloop_ripup_net, net_span, scoped_ripup_route, InloopStats, InloopSweep,
    EXPLORE_BBOX_MARGIN_MIN, EXPLORE_BBOX_SPAN_MULT, INLOOP_SWEEP_WALL_SECS,
    MAX_RIPUP_ATTEMPTS_PER_RUN,
};
use route_net::{partial_census, route_net_corridor, route_net_raster};
use segment::astar_probe;

const PROGRESS_EVERY_NETS: usize = 5000;
const PROGRESS_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

const NET_DEADLINE_BASE_MS: u64 = 2000;
const NET_DEADLINE_PER_SINK_MS: u64 = 10;

const HIGH_FANOUT_MIN_USERS: usize = 20;
const PRESENT_COST_CAP: f64 = 8.0;
/// The in-loop reroute gets this multiple of the per-sink cap: with the
/// corridor just emptied, a success lands well under it.
const INLOOP_REROUTE_LIMIT_MULT: usize = 2;
const INLOOP_REROUTE_LIMIT_DEFAULT: usize = 100_000;
/// History added to every node of a failed cleanup sink's corridor, so later
/// iterations steer away from it.
const CORRIDOR_HISTORY_BUMP: f64 = 0.5;

fn needs_routing(ctx: &Context, net: NetId) -> bool {
    let n = ctx.net(net);
    n.is_alive() && n.has_driver() && n.num_users() > 0 && !net_fully_routed(ctx, net)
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

fn is_const_net(ctx: &Context, net: NetId) -> bool {
    matches!(net_const_value(ctx, net), Ok(Some(_)))
}

fn unfinished_nets(ctx: &Context, scope: &RouteScope) -> Vec<NetId> {
    scope
        .nets()
        .iter()
        .copied()
        .filter(|&net| needs_routing(ctx, net))
        .collect()
}

#[derive(Debug, Clone)]
pub struct RasterRouterCfg {
    pub max_iterations: usize,
    pub initial_cong_weight: f32,
    pub cong_growth: f32,
    pub filter_radius: f32,
    /// Tiles added around each net's bbox for A* pruning; 0 searches the whole chip.
    pub bbox_margin: i32,
    /// Grow each net nearest-sink first, searching inside a rasterized
    /// corridor per sink instead of bbox-pruned A*.
    pub use_corridor: bool,
    /// Per-sink A* pop budget; `None` uses the kernel default. A flat cap stops
    /// doomed sinks from dominating total pops at the cost of late finds.
    pub sink_visit_limit: Option<usize>,
    /// Pop budget for the per-iteration cleanup A*; `None` keeps the derived default.
    pub cleanup_visit_limit: Option<usize>,
    /// Pop budget for the exclusive finisher's per-sink A*. `None` uses the
    /// derived default, which scales with the square of the distance to the tree;
    /// the flat negotiation cap starves the finisher's long sinks.
    pub finish_visit_limit: Option<usize>,
    /// Base of the finisher's per-net wall-clock budget (plus 10ms per sink).
    /// `None` removes it, leaving `finish_visit_limit` as the only bound.
    pub finish_net_deadline: Option<std::time::Duration>,
    /// Drop the per-iteration cleanup stage. Also rips up partial trees at the
    /// gate, since they are preserved only for cleanup A* to extend.
    pub skip_cleanup: bool,
    /// Run the scoped rip-up sweep on every failed net at the end of each
    /// pass, and restrict the cleanup stage to const and global nets.
    pub inloop_ripup: bool,
    /// PathFinder-style negotiation: wires may be over-subscribed within a
    /// pass, priced by present and historical over-use, and plans commit only
    /// once no wire is shared. Lets displacement chain, which exclusive binding
    /// cannot.
    pub overuse: bool,
    pub verbose: bool,
}

impl Default for RasterRouterCfg {
    fn default() -> Self {
        Self {
            max_iterations: 3,
            initial_cong_weight: 0.05,
            cong_growth: 1.1,
            filter_radius: 1.0,
            bbox_margin: 8,
            use_corridor: false,
            sink_visit_limit: None,
            cleanup_visit_limit: None,
            finish_visit_limit: None,
            finish_net_deadline: Some(std::time::Duration::from_millis(NET_DEADLINE_BASE_MS)),
            skip_cleanup: false,
            inloop_ripup: false,
            overuse: false,
            verbose: false,
        }
    }
}

pub struct RasterRouter;

impl super::Router for RasterRouter {
    type Config = RasterRouterCfg;

    fn route_scope(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        scope: &RouteScope,
    ) -> Result<(), RouterError> {
        for &net in scope.nets() {
            collect_sink_wires(ctx, net)?;
        }
        if cfg.overuse {
            route_nets_overuse(ctx, cfg, scope)
        } else {
            route_nets_exclusive(ctx, cfg, scope)
        }
    }
}

/// Binds the free BEL-pin wires of `nets`, so no route can claim a node containing another
/// net's pin (adjacent BEL outputs can share one), and returns those it bound.
fn reserve_pins(ctx: &mut Context, nets: &[NetId]) -> Vec<(WireId, NetId)> {
    let mut pin_wires: Vec<(WireId, NetId)> = Vec::new();
    for &net in nets {
        let n = ctx.net(net);
        if !n.is_alive() || !n.has_driver() {
            continue;
        }
        let pins = n
            .driver_cell_port()
            .into_iter()
            .chain(n.users().iter().copied().filter(|user| user.is_valid()));
        pin_wires.extend(pins.filter_map(|pin| Some((ctx.cell_pin_wire(pin).ok()?, net))));
    }
    let mut conflicts = 0usize;
    let mut reserved = Vec::with_capacity(pin_wires.len());
    for (wire, net) in pin_wires {
        match ctx.wire_binding(wire) {
            Some((owner, _)) => conflicts += usize::from(owner != net),
            None => {
                ctx.bind_wire(wire, net, PlaceStrength::Strong);
                reserved.push((wire, net));
            }
        }
    }
    eprintln!(
        "RasterRouter: pre-reserved {} BEL-pin wires ({} conflicts)",
        reserved.len(),
        conflicts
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

/// Exclusive-binding pass loop: every wire has at most one owner and plans
/// bind as they apply. Also the over-use path's finisher for const, clock and
/// leftover nets.
fn route_nets_exclusive(
    ctx: &mut Context,
    cfg: &RasterRouterCfg,
    scope: &RouteScope,
) -> Result<(), RouterError> {
    // EISENJOCH_SKIP_PIN_RESERVE: skip it; reservation binds whole nodes and
    // can block local routes in dense tiles.
    let reserved = if crate::env::flag("EISENJOCH_SKIP_PIN_RESERVE") {
        Vec::new()
    } else {
        reserve_pins(ctx, scope.nets())
    };
    let outcome = run_exclusive_passes(ctx, cfg, scope);
    release_pins(ctx, &reserved);
    outcome?;
    validate_nets(ctx, scope.nets())
}

fn run_exclusive_passes(
    ctx: &mut Context,
    cfg: &RasterRouterCfg,
    scope: &RouteScope,
) -> Result<(), RouterError> {
    {
        let chip_w = ctx.chipdb().width();
        let chip_h = ctx.chipdb().height();

        eprintln!(
            "RasterRouter: {} nets on {}x{}",
            scope.nets().len(),
            chip_w,
            chip_h,
        );

        let mut cong = CongestionMap::new(chip_w, chip_h);
        let mut cong_weight = cfg.initial_cong_weight;
        let mut best_routed = 0usize;

        let neg_cfg = super::negotiation::NegotiationCfg::default();
        let mut neg_state = super::negotiation::NegotiationState::new(neg_cfg);

        let lookahead = super::search::lookahead::Lookahead::build(ctx);

        let mut run_ripup_budget: u32 = MAX_RIPUP_ATTEMPTS_PER_RUN;

        // Their wide explore drained, and the graph it crosses is fixed for the run.
        let mut unreachable_sinks_for_run: FxHashSet<(NetId, WireId)> = FxHashSet::default();

        for iter in 0..cfg.max_iterations {
            let nets_to_route: Vec<NetId>;

            if iter == 0 {
                nets_to_route = unfinished_nets(ctx, scope);
                cong.reset_usage();
            } else {
                // Empty-tree nets use no wires, so `find_congested_nets`
                // cannot surface them; they are retried separately below.
                let mut congested = neg_state.find_congested_nets(&ctx.design);
                congested.retain(|&net| scope.contains(net));
                // Sticky nets keep their tree for cleanup A* to extend; ripping
                // a partial and routing from scratch tends to repeat the failure.
                let mut preserved_trees = 0usize;
                let mut bumped_in_pass = 0usize;
                let mut to_retry: Vec<NetId> = Vec::with_capacity(congested.len());
                for &net in &congested {
                    if neg_state.is_sticky(net) {
                        preserved_trees += 1;
                        continue;
                    }
                    neg_state.remove_net_usage(&ctx.design, net);
                    scope.rip_up(ctx, net);
                    neg_state.bump_rip_up(net);
                    bumped_in_pass += 1;
                    to_retry.push(net);
                }
                let mut ripped_partials = 0usize;
                for net in unfinished_nets(ctx, scope) {
                    if scope.has_not_grown(ctx, net) {
                        to_retry.push(net);
                    } else if cfg.skip_cleanup {
                        // Usage is read off `net.wires()`, so release it before unrouting.
                        neg_state.remove_net_usage(&ctx.design, net);
                        scope.rip_up(ctx, net);
                        ripped_partials += 1;
                        to_retry.push(net);
                    } else {
                        // Partials stay for cleanup A* to extend.
                        neg_state.ever_seen_partial.insert(net);
                        preserved_trees += 1;
                    }
                }
                if cfg.skip_cleanup {
                    eprintln!(
                        "  pass {} gate: {} partials ripped up",
                        iter, ripped_partials
                    );
                }
                eprintln!(
                    "  pass {} gate: bumped={} sticky_skipped={} (threshold={})",
                    iter, bumped_in_pass, preserved_trees, neg_state.cfg.sticky_ripup_threshold,
                );
                to_retry.sort_unstable();
                to_retry.dedup();
                if to_retry.is_empty() && preserved_trees == 0 {
                    eprintln!(
                        "RasterRouter: no wire congestion at pass {}, validating",
                        iter
                    );
                    return Ok(());
                }
                cong.update_history();
                cong_weight *= cfg.cong_growth;
                cong.reset_usage();
                for &net in scope.nets() {
                    for &wire in ctx.net(net).wires().keys() {
                        cong.add_usage(wire.tile(), 1.0);
                    }
                }
                nets_to_route = to_retry;
            }

            let mut ordered_nets: Vec<NetId> = nets_to_route;
            ordered_nets.sort_by_key(|&net| std::cmp::Reverse(ctx.net(net).num_users()));

            if iter == 0 {
                let top5: Vec<usize> = ordered_nets
                    .iter()
                    .take(5)
                    .map(|&net| ctx.net(net).num_users())
                    .collect();
                eprintln!("  priority top-5 (fanout): {:?}", top5);
            }

            let mut hf_nets: Vec<NetId> = Vec::new();
            let mut lf_nets: Vec<NetId> = Vec::new();
            for &net in &ordered_nets {
                if ctx.net(net).num_users() >= HIGH_FANOUT_MIN_USERS {
                    hf_nets.push(net);
                } else {
                    lf_nets.push(net);
                }
            }

            let mut hf_routed = 0usize;
            let mut apply_conflicts = 0usize;
            let mut empty_plans = 0usize;
            for &net in &hf_nets {
                let result = if cfg.use_corridor {
                    route_net_corridor(ctx, net, &cong, cong_weight, cfg)
                } else {
                    route_net_raster(ctx, net, &cong, cong_weight, cfg)
                };
                if let Ok(plan) = result {
                    if plan.source_wire.is_valid() && !plan.sink_routes.is_empty() {
                        match apply_route_plan(ctx, &plan) {
                            Ok(()) => {
                                for sr in &plan.sink_routes {
                                    for &pip in &sr.pips {
                                        let tile = ctx.chipdb().pip_dst_wire(pip).tile();
                                        cong.add_usage(tile, 1.0);
                                    }
                                }
                                hf_routed += 1;
                            }
                            Err(_conflict) => {
                                apply_conflicts += 1;
                            }
                        }
                    } else {
                        empty_plans += 1;
                    }
                } else {
                    empty_plans += 1;
                }
            }

            if iter == 0 && !hf_nets.is_empty() {
                eprintln!(
                    "  high-fanout: {}/{} routed sequentially",
                    hf_routed,
                    hf_nets.len()
                );
            }

            // Sequential so each plan sees prior applies; parallel planning
            // races through the same nodes and most plans fail to bind.
            let mut routed = hf_routed;
            let mut failed = hf_nets.len() - hf_routed;

            // Progress on a wall-time cadence too: a slow pass may never reach
            // the next net-count milestone.
            let t_lf = std::time::Instant::now();
            let mut last_progress = t_lf;
            for (i, &net) in lf_nets.iter().enumerate() {
                let result = if cfg.use_corridor {
                    route_net_corridor(ctx, net, &cong, cong_weight, cfg)
                } else {
                    route_net_raster(ctx, net, &cong, cong_weight, cfg)
                };
                match result {
                    Ok(plan) if plan.source_wire.is_valid() && !plan.sink_routes.is_empty() => {
                        match apply_route_plan(ctx, &plan) {
                            Ok(()) => {
                                for sr in &plan.sink_routes {
                                    for &pip in &sr.pips {
                                        let tile = ctx.chipdb().pip_dst_wire(pip).tile();
                                        cong.add_usage(tile, 1.0);
                                    }
                                }
                                routed += 1;
                            }
                            Err(_conflict) => {
                                failed += 1;
                                apply_conflicts += 1;
                            }
                        }
                    }
                    _ => {
                        failed += 1;
                        empty_plans += 1;
                    }
                }
                if cfg.verbose
                    && ((i + 1) % PROGRESS_EVERY_NETS == 0
                        || last_progress.elapsed() >= PROGRESS_INTERVAL)
                {
                    last_progress = std::time::Instant::now();
                    let secs = t_lf.elapsed().as_secs_f64();
                    eprintln!(
                        "  pass {} progress: {}/{} lf nets, routed={}, failed={}, {:.1}s, {:.2} nets/s  astar:{}",
                        iter,
                        i + 1,
                        lf_nets.len(),
                        routed,
                        failed,
                        secs,
                        (i + 1) as f64 / secs,
                        astar_probe::summary(),
                    );
                }
            }

            neg_state.update_usage(&ctx.design);
            neg_state.update_history();
            neg_state.present_cost *= neg_state.cfg.present_cost_growth;
            neg_state.present_cost = neg_state.present_cost.min(PRESENT_COST_CAP);

            let congested = cong.num_congested_tiles();
            let wire_congested = neg_state.count_congested_wires();

            eprintln!(
                "RasterRouter pass {}: routed={}, failed={}, tile_cong={}, wire_cong={}, max_usage={:.0}, wl={}, cong_w={:.2}",
                iter, routed, failed, congested, wire_congested, cong.max_usage(), routed, cong_weight,
            );
            eprintln!("  pass {} astar: {}", iter, astar_probe::summary());
            eprintln!(
                "  pass {} failmode: apply_conflicts={} empty_plans={}  astar:{}",
                iter,
                apply_conflicts,
                empty_plans,
                astar_probe::summary(),
            );
            eprintln!("  pass {} partials: {}", iter, partial_census::summary());

            best_routed = best_routed.max(routed);

            // Not only this pass's nets, so sticky nets skipped at the gate still get
            // their missing sinks completed.
            let mut failed_nets = unfinished_nets(ctx, scope);
            if failed_nets.is_empty() {
                eprintln!("RasterRouter: all nets routed at pass {}", iter);
                return Ok(());
            }
            // Each in-loop attempt fully routes the net or rolls back exactly,
            // so partial trees survive a failed try.
            if cfg.inloop_ripup {
                let wire_penalty: FxHashMap<WireId, crate::common::DelayT> = neg_state
                    .wire_history
                    .iter()
                    .map(|(&w, &h)| {
                        (
                            w,
                            (h * neg_state.cfg.history_cost_multiplier) as crate::common::DelayT,
                        )
                    })
                    .collect();
                let sweep = InloopSweep {
                    scope,
                    cfg,
                    wire_penalty: &wire_penalty,
                    lookahead: &lookahead,
                    reroute_limit: cfg
                        .sink_visit_limit
                        .map(|v| v * INLOOP_REROUTE_LIMIT_MULT)
                        .unwrap_or(INLOOP_REROUTE_LIMIT_DEFAULT),
                };
                let mut victim_ledger: FxHashMap<NetId, u32> = FxHashMap::default();
                let mut stats = InloopStats::default();
                let t_sweep = std::time::Instant::now();
                let mut last_sweep_report = t_sweep;
                // Shortest spans first so the wall budget goes where attempts are cheap.
                let mut sweep_targets: Vec<(NetId, i32)> =
                    failed_nets.iter().map(|&n| (n, net_span(ctx, n))).collect();
                sweep_targets.sort_by_key(|&(n, span)| (span, n));
                let mut sweep_visited = 0usize;
                for (i, &(net, _)) in sweep_targets.iter().enumerate() {
                    if t_sweep.elapsed().as_secs() >= INLOOP_SWEEP_WALL_SECS {
                        break;
                    }
                    sweep_visited = i + 1;
                    if cfg.verbose && last_sweep_report.elapsed() >= PROGRESS_INTERVAL {
                        last_sweep_report = std::time::Instant::now();
                        eprintln!(
                            "  inloop_ripup progress: {}/{} nets, nets_rec={}, sinks_rec={}, ripups={}, {:.1}s",
                            i,
                            sweep_targets.len(),
                            stats.nets_recovered,
                            stats.sinks_recovered,
                            stats.ripups,
                            t_sweep.elapsed().as_secs_f64(),
                        );
                    }
                    inloop_ripup_net(
                        ctx,
                        net,
                        &sweep,
                        &mut neg_state,
                        &mut victim_ledger,
                        &mut unreachable_sinks_for_run,
                        &mut stats,
                    );
                }
                eprintln!(
                    "  inloop_ripup pass {}: visited={}/{} attempted={} nets_rec={} sinks_rec={} free_ext={} ripups={} {:.1}s skip[dead_cache={} fanout={} too_many={} ledger={}] explore[capped_tight={} wide_found={} capped_wide={} dead_short={} dead_mid={} dead_long={}] fail[extend={} victim={}]",
                    iter,
                    sweep_visited,
                    sweep_targets.len(),
                    stats.attempted,
                    stats.nets_recovered,
                    stats.sinks_recovered,
                    stats.free_extends,
                    stats.ripups,
                    t_sweep.elapsed().as_secs_f64(),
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
                failed_nets = unfinished_nets(ctx, scope);
                failed = failed_nets.len();
                // Ordinary nets had their in-loop chance; cleanup keeps const and global nets.
                if !cfg.skip_cleanup {
                    failed_nets.retain(|&n| is_const_net(ctx, n) || is_global_net(ctx, n));
                }
            }

            if cfg.skip_cleanup {
                // Recounted: `routed` includes nets applied with sinks missing.
                let empty_trees = failed_nets
                    .iter()
                    .filter(|&&n| ctx.net(n).wires().is_empty())
                    .count();
                failed = failed_nets.len();
                eprintln!(
                    "  skip_cleanup: {} unrouted ({} empty, {} partial)",
                    failed,
                    empty_trees,
                    failed - empty_trees,
                );
            } else if !failed_nets.is_empty() {
                failed_nets.sort_by_key(|&n| cleanup_priority(ctx, n));

                if !failed_nets.is_empty() {
                    let wire_penalty: FxHashMap<WireId, crate::common::DelayT> = neg_state
                        .wire_history
                        .iter()
                        .map(|(&w, &h)| {
                            (
                                w,
                                (h * neg_state.cfg.history_cost_multiplier)
                                    as crate::common::DelayT,
                            )
                        })
                        .collect();

                    eprintln!(
                        "RasterRouter: A* cleanup for {} failed nets (iter {})",
                        failed_nets.len(),
                        iter,
                    );

                    let mut cleanup_routed = 0usize;
                    let mut cleanup_ripups = 0usize;
                    let t_cleanup = std::time::Instant::now();
                    let mut last_cleanup_report = t_cleanup;

                    for (cleanup_i, &net) in failed_nets.iter().enumerate() {
                        if cfg.verbose && last_cleanup_report.elapsed() >= PROGRESS_INTERVAL {
                            last_cleanup_report = std::time::Instant::now();
                            let secs = t_cleanup.elapsed().as_secs_f64();
                            eprintln!(
                                "  cleanup progress: {}/{} nets, routed={}, ripups={}, {:.1}s, {:.2} nets/s",
                                cleanup_i,
                                failed_nets.len(),
                                cleanup_routed,
                                cleanup_ripups,
                                secs,
                                cleanup_i as f64 / secs,
                            );
                        }
                        let source_wire = match resolve_source_wire(ctx, net) {
                            Ok(Some(w)) => w,
                            _ => continue,
                        };

                        let mut sink_wires = collect_sink_wires(ctx, net)?;

                        let (sx, sy) = ctx.chipdb().tile_xy(source_wire.tile());
                        sink_wires.sort_by_key(|&sw| {
                            let (wx, wy) = ctx.chipdb().tile_xy(sw.tile());
                            (wx - sx).abs() + (wy - sy).abs()
                        });

                        let mut tree_wires = net_tree(ctx, net, source_wire);

                        let global = is_global_net(ctx, net);

                        let mut sink_routes = Vec::new();

                        for &sink_wire in &sink_wires {
                            if tree_wires.contains(&sink_wire) {
                                sink_routes.push(SinkRoute {
                                    sink_wire,
                                    pips: vec![],
                                });
                                continue;
                            }

                            let (sink_tx_early, sink_ty_early) =
                                ctx.chipdb().tile_xy(sink_wire.tile());
                            let manhattan = (sink_tx_early - sx).abs() + (sink_ty_early - sy).abs();

                            let cleanup_margin =
                                EXPLORE_BBOX_MARGIN_MIN.max(manhattan * EXPLORE_BBOX_SPAN_MULT);
                            // Dedicated global routing can run far outside the
                            // sinks' box, so global nets search the whole chip.
                            let cleanup_bbox = if global {
                                BoundingBox {
                                    x0: 0,
                                    y0: 0,
                                    x1: ctx.chipdb().width() - 1,
                                    y1: ctx.chipdb().height() - 1,
                                }
                            } else {
                                crate::metrics::compute_bbox(ctx, net, cleanup_margin)
                            };
                            let per_sink_limit: Option<usize> = cfg.cleanup_visit_limit;

                            let query = MazeQuery {
                                net,
                                src_wires: &tree_wires,
                                dst_wire: sink_wire,
                                wire_penalty: &wire_penalty,
                                bbox: Some(&cleanup_bbox),
                                lookahead: Some(&lookahead),
                                visit_limit: per_sink_limit,
                            };
                            let pips_opt = astar_grow_net(ctx, &query);
                            if pips_opt.is_none()
                                && crate::env::flag("EISENJOCH_RASTER_CLEANUP_TRACE")
                            {
                                let (_, trace) = astar_route_with_trace(ctx, &query);
                                let net_name = ctx.name_of(ctx.net(net).name_id()).to_owned();
                                let (sxt, syt) = ctx.chipdb().tile_xy(sink_wire.tile());
                                let exit_label = match trace.exit {
                                    AStarExit::Reached => "Reached",
                                    AStarExit::VisitLimit => "VisitLimit",
                                    AStarExit::HeapDrained => "HeapDrained",
                                };
                                eprintln!(
                                        "  cleanup_fail: net='{}' sink=({},{}) manhattan={} exit={} visits={} budget={} visited_wires={}",
                                        net_name,
                                        sxt,
                                        syt,
                                        manhattan,
                                        exit_label,
                                        trace.visit_count,
                                        trace.max_visits,
                                        trace.visited.len(),
                                    );
                            }

                            match pips_opt {
                                Some(pips) => {
                                    tree_wires.extend(path_wires(ctx.chipdb(), &pips));
                                    sink_routes.push(SinkRoute { sink_wire, pips });
                                }
                                None => {
                                    let (sink_tx, sink_ty) = ctx.chipdb().tile_xy(sink_wire.tile());
                                    let (_path, corridor_tiles) = raster_corridor(
                                        sx,
                                        sy,
                                        sink_tx,
                                        sink_ty,
                                        &cong,
                                        cong_weight,
                                        cfg.filter_radius,
                                    );
                                    // Once per node: a node crossing several
                                    // corridor tiles is still one conductor.
                                    let mut corridor_nodes: FxHashSet<WireId> =
                                        FxHashSet::default();
                                    for &tile in &corridor_tiles {
                                        let num_wires =
                                            ctx.chipdb().tile_type(tile).wires.get().len();
                                        for wi in 0..num_wires {
                                            let w = ctx
                                                .chipdb()
                                                .canonical_wire(WireId::new(tile, wi as i32));
                                            if corridor_nodes.insert(w) {
                                                *neg_state.wire_history.entry(w).or_insert(0.0) +=
                                                    CORRIDOR_HISTORY_BUMP;
                                            }
                                        }
                                    }
                                    continue;
                                }
                            }
                        }

                        // Other nets block the corridor: rip up the blockers,
                        // reroute all, roll back on failure.
                        let fully_blocked = sink_routes.iter().all(|sink| sink.pips.is_empty())
                            && scope.has_not_grown(ctx, net)
                            && needs_routing(ctx, net);
                        if fully_blocked
                            && run_ripup_budget > 0
                            && scoped_ripup_route(
                                ctx,
                                net,
                                scope,
                                &wire_penalty,
                                &lookahead,
                                &mut run_ripup_budget,
                                &mut neg_state,
                            )
                        {
                            cleanup_routed += 1;
                            cleanup_ripups += 1;
                            continue;
                        }

                        if !sink_routes.is_empty() {
                            let plan = RoutePlan {
                                net,
                                source_wire,
                                sink_routes,
                            };
                            if apply_route_plan(ctx, &plan).is_ok() && net_fully_routed(ctx, net) {
                                cleanup_routed += 1;
                            }
                        }
                    }

                    // Recounted: `routed` includes partial nets, and sticky nets are not
                    // in `ordered_nets`.
                    failed = unfinished_nets(ctx, scope).len();
                    eprintln!(
                        "  A* cleanup: +{} fully-routed, {} still partial/failed",
                        cleanup_routed, failed,
                    );
                }
            }

            if failed == 0 {
                eprintln!("RasterRouter: all nets routed at pass {}", iter);
                return Ok(());
            }
        }

        eprintln!(
            "RasterRouter: {} passes, best_routed={}, congested={}",
            cfg.max_iterations,
            best_routed,
            cong.num_congested_tiles(),
        );
        Err(RouterError::Congestion(
            cfg.max_iterations,
            Congested::Tiles(cong.num_congested_tiles()),
        ))
    }
}
