//! Raster router: per-sink A* steered by Gupta-Sproull tile corridors,
//! iterated with congestion feedback, rip-up and an A* cleanup stage.

mod corridor;
mod overuse;
mod ripup;
mod route_net;
mod segment;

use crate::chipdb::WireId;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use rustc_hash::{FxHashMap, FxHashSet};

use super::net::{
    apply_route_plan, collect_routable_nets, collect_sink_wires, find_local_const_pip,
    is_global_net, net_fully_routed, resolve_source_wire, source_wire_const_value, unroute_net,
    RoutePlan, SinkRoute,
};
use super::search::astar::AStarExit;
use super::search::query::{astar_route, astar_route_with_trace, MazeQuery};
use super::validate::validate_all_routed;
use super::RouterError;
use corridor::{raster_corridor, CongestionMap};
use overuse::route_nets_overuse;
use ripup::{
    inloop_ripup_net, scoped_ripup_route, InloopStats, InloopSweep, EXPLORE_BBOX_MARGIN_MIN,
    EXPLORE_BBOX_SPAN_MULT, INLOOP_SWEEP_WALL_SECS, MAX_RIPUP_ATTEMPTS_PER_RUN,
};
use route_net::{partial_census, route_net_greedy, route_net_raster};
use segment::astar_probe;

#[derive(Debug, Clone)]
pub struct RasterRouterCfg {
    pub max_iterations: usize,
    pub initial_cong_weight: f32,
    pub cong_growth: f32,
    pub filter_radius: f32,
    pub beam_width: usize,
    pub max_beam_steps: usize,
    /// Tiles added around each net's bbox for A* pruning; 0 searches the whole chip.
    pub bbox_margin: i32,
    /// Route each sink along a rasterized corridor instead of bbox-pruned A*.
    pub use_greedy: bool,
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
            beam_width: 128,
            max_beam_steps: 1000,
            bbox_margin: 8,
            use_greedy: false,
            sink_visit_limit: None,
            cleanup_visit_limit: None,
            finish_visit_limit: None,
            finish_net_deadline: Some(std::time::Duration::from_millis(2000)),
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

    fn route(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), RouterError> {
        let nets = collect_routable_nets(ctx);
        self.route_nets(ctx, cfg, &nets)
    }

    fn route_nets(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        nets: &[NetId],
    ) -> Result<(), RouterError> {
        if cfg.overuse {
            route_nets_overuse(ctx, cfg, nets)
        } else {
            route_nets_exclusive(ctx, cfg, nets)
        }
    }
}

/// Exclusive-binding pass loop: every wire has at most one owner and plans
/// bind as they apply. Also the over-use path's finisher for const, clock and
/// leftover nets.
fn route_nets_exclusive(
    ctx: &mut Context,
    cfg: &RasterRouterCfg,
    nets: &[NetId],
) -> Result<(), RouterError> {
    {
        let chip_w = ctx.chipdb().width();
        let chip_h = ctx.chipdb().height();

        eprintln!(
            "RasterRouter: {} nets on {}x{}, beam_width={}, max_steps={}",
            nets.len(),
            chip_w,
            chip_h,
            cfg.beam_width,
            cfg.max_beam_steps,
        );

        let mut cong = CongestionMap::new(chip_w, chip_h);
        let mut cong_weight = cfg.initial_cong_weight;
        let mut best_routed = 0usize;
        let mut best_wl = 0u64;

        // Bind every net's BEL-pin wires up front so no route can claim a
        // node containing another net's pin (adjacent BEL outputs can share one).
        let mut pin_wires: Vec<(crate::chipdb::WireId, NetId)> = Vec::new();
        for &net in nets {
            let n = ctx.net(net);
            if !n.is_alive() || !n.has_driver() {
                continue;
            }
            if let Some(driver) = n.driver_cell_port() {
                if let Some(bel) = ctx.cell(driver.cell).bel() {
                    if let Some(w) = bel.pin_wire(driver.port) {
                        pin_wires.push((w.id(), net));
                    }
                }
            }
            for user in n.users() {
                if !user.is_valid() {
                    continue;
                }
                if let Some(ubel) = ctx.cell(user.cell).bel() {
                    if let Some(uw) = ubel.pin_wire(user.port) {
                        pin_wires.push((uw.id(), net));
                    }
                }
            }
        }
        let mut reservations_applied = 0usize;
        let mut reservation_conflicts = 0usize;
        // EISENJOCH_SKIP_PIN_RESERVE: skip it; reservation binds whole nodes and
        // can block local routes in dense tiles.
        if !crate::env::flag("EISENJOCH_SKIP_PIN_RESERVE") {
            for (wire, net) in pin_wires {
                match ctx.try_bind_wire_node(wire, net, crate::common::PlaceStrength::Strong) {
                    Ok(()) => reservations_applied += 1,
                    Err(_) => reservation_conflicts += 1,
                }
            }
        }
        eprintln!(
            "RasterRouter: pre-reserved {} BEL-pin wires ({} conflicts)",
            reservations_applied, reservation_conflicts
        );

        let neg_cfg = super::negotiation::NegotiationCfg::default();
        let mut neg_state = super::negotiation::NegotiationState::new(neg_cfg);

        let lookahead = super::search::lookahead::Lookahead::build(ctx);

        // Shared across all passes of this run.
        let mut ripup_budget: u32 = MAX_RIPUP_ATTEMPTS_PER_RUN;

        // (net, sink) pairs whose wide unbound explore drained; the unbound
        // graph is fixed, so they stay unreachable for the whole run.
        let mut inloop_dead: FxHashSet<(NetId, WireId)> = FxHashSet::default();

        for iter in 0..cfg.max_iterations {
            let nets_to_route: Vec<NetId>;

            if iter == 0 {
                nets_to_route = nets.to_vec();
                cong.reset_usage();
            } else {
                // Empty-tree nets use no wires, so `find_congested_nets`
                // cannot surface them; they are retried separately below.
                let congested = neg_state.find_congested_nets(&ctx.design);
                // Sticky nets keep their tree for cleanup A* to extend; ripping
                // a partial and routing from scratch tends to repeat the failure.
                let mut sticky_skipped = 0usize;
                let mut bumped_in_pass = 0usize;
                let mut to_retry: Vec<NetId> = Vec::with_capacity(congested.len());
                for &net in &congested {
                    if neg_state.is_sticky(net) {
                        sticky_skipped += 1;
                        continue;
                    }
                    neg_state.remove_net_usage(&ctx.design, net);
                    if !ctx.net(net).wires().is_empty() {
                        unroute_net(ctx, net);
                    }
                    neg_state.bump_rip_up(net);
                    bumped_in_pass += 1;
                    to_retry.push(net);
                }
                let mut partials_to_rip: Vec<NetId> = Vec::new();
                for idx in ctx.design.iter_net_indices() {
                    let n = ctx.net(idx);
                    if !n.is_alive() || !n.has_driver() || n.num_users() == 0 {
                        continue;
                    }
                    let empty = n.wires().is_empty();
                    if empty || !net_fully_routed(ctx, idx) {
                        if !empty && cfg.skip_cleanup {
                            // Ripped up after the loop: `iter_net_indices`
                            // holds ctx immutably.
                            partials_to_rip.push(idx);
                            continue;
                        }
                        if !empty {
                            // Partials stay for cleanup A* to extend.
                            neg_state.ever_seen_partial.insert(idx);
                            sticky_skipped += 1;
                            continue;
                        }
                        to_retry.push(idx);
                    }
                }
                // Usage is read off `net.wires()`, so release it before unrouting.
                for &idx in &partials_to_rip {
                    neg_state.remove_net_usage(&ctx.design, idx);
                    unroute_net(ctx, idx);
                    to_retry.push(idx);
                }
                if cfg.skip_cleanup {
                    eprintln!(
                        "  pass {} gate: {} partials ripped up",
                        iter,
                        partials_to_rip.len()
                    );
                }
                eprintln!(
                    "  pass {} gate: bumped={} sticky_skipped={} (threshold={})",
                    iter, bumped_in_pass, sticky_skipped, neg_state.cfg.sticky_ripup_threshold,
                );
                to_retry.sort_unstable();
                to_retry.dedup();
                if to_retry.is_empty() && sticky_skipped == 0 {
                    eprintln!(
                        "RasterRouter: no wire congestion at pass {}, validating",
                        iter
                    );
                    return validate_all_routed(ctx);
                }
                cong.update_history();
                cong_weight *= cfg.cong_growth;
                cong.reset_usage();
                for &net in nets {
                    for &wire in ctx.net(net).wires().keys() {
                        cong.add_usage(wire.tile(), 1.0);
                    }
                }
                nets_to_route = to_retry;
            }

            let mut sorted_nets: Vec<(NetId, f64)> = nets_to_route
                .iter()
                .map(|&net| {
                    let n_users = ctx.net(net).num_users() as f64;
                    let score = n_users * 100.0;
                    (net, score)
                })
                .collect();
            sorted_nets.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap());

            if iter == 0 {
                let top5: Vec<(f64, usize)> = sorted_nets
                    .iter()
                    .take(5)
                    .map(|(net, s)| (*s, ctx.net(*net).num_users()))
                    .collect();
                eprintln!("  priority top-5 (score, fanout): {:?}", top5);
            }

            let ordered_nets: Vec<NetId> = sorted_nets.iter().map(|x| x.0).collect();

            let hf_cutoff = 20usize;
            let mut hf_nets: Vec<NetId> = Vec::new();
            let mut lf_nets: Vec<NetId> = Vec::new();
            for &net in &ordered_nets {
                if ctx.net(net).num_users() >= hf_cutoff {
                    hf_nets.push(net);
                } else {
                    lf_nets.push(net);
                }
            }

            let mut hf_routed = 0usize;
            let mut apply_conflicts = 0usize;
            let mut empty_plans = 0usize;
            for &net in &hf_nets {
                let result = if cfg.use_greedy {
                    route_net_greedy(ctx, net, &cong, cong_weight, cfg)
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
                let result = if cfg.use_greedy {
                    route_net_greedy(ctx, net, &cong, cong_weight, cfg)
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
                    && ((i + 1) % 5000 == 0
                        || last_progress.elapsed() >= std::time::Duration::from_secs(60))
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
            neg_state.present_cost = neg_state.present_cost.min(8.0);

            let congested = cong.num_congested_tiles();
            let wire_congested = neg_state.count_congested_wires();
            let wl = routed as u64;

            eprintln!(
                "RasterRouter pass {}: routed={}, failed={}, tile_cong={}, wire_cong={}, max_usage={:.0}, wl={}, cong_w={:.2}",
                iter, routed, failed, congested, wire_congested, cong.max_usage(), wl, cong_weight,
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

            if routed > best_routed || (routed == best_routed && wl < best_wl) {
                best_routed = routed;
                best_wl = wl;
            }

            if congested == 0 && wire_congested == 0 && failed == 0 {
                eprintln!("RasterRouter: converged at pass {}", iter);
                return Ok(());
            }

            // All alive nets, not just `ordered_nets`, so sticky nets skipped
            // at the gate still get their missing sinks completed.
            let mut failed_nets: Vec<NetId> = ctx
                .design
                .iter_net_indices()
                .filter(|&net| {
                    let n = ctx.net(net);
                    n.is_alive()
                        && n.has_driver()
                        && n.num_users() > 0
                        && !net_fully_routed(ctx, net)
                })
                .collect();
            // Each in-loop attempt fully routes the net or rolls back exactly,
            // so partial trees survive a failed try.
            if cfg.inloop_ripup && !failed_nets.is_empty() {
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
                    cfg,
                    wire_penalty: &wire_penalty,
                    lookahead: &lookahead,
                    // Twice the per-sink cap: with the corridor just emptied, a
                    // success lands well under it.
                    reroute_limit: cfg.sink_visit_limit.map(|v| v * 2).unwrap_or(100_000),
                };
                let mut victim_ledger: FxHashMap<NetId, u32> = FxHashMap::default();
                let mut stats = InloopStats::default();
                let t_sweep = std::time::Instant::now();
                let mut last_sweep_report = t_sweep;
                // Shortest spans first so the wall budget goes where attempts are cheap.
                let mut sweep_targets: Vec<(NetId, i32)> = failed_nets
                    .iter()
                    .map(|&n| {
                        let bb = crate::metrics::compute_bbox(ctx, n, 0);
                        (n, (bb.x1 - bb.x0).max(bb.y1 - bb.y0).max(0))
                    })
                    .collect();
                sweep_targets.sort_by_key(|&(n, span)| (span, n));
                let mut sweep_visited = 0usize;
                for (i, &(net, _)) in sweep_targets.iter().enumerate() {
                    if t_sweep.elapsed().as_secs() >= INLOOP_SWEEP_WALL_SECS {
                        break;
                    }
                    sweep_visited = i + 1;
                    if cfg.verbose
                        && last_sweep_report.elapsed() >= std::time::Duration::from_secs(60)
                    {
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
                        &mut inloop_dead,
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
                failed_nets = ctx
                    .design
                    .iter_net_indices()
                    .filter(|&net| {
                        let n = ctx.net(net);
                        n.is_alive()
                            && n.has_driver()
                            && n.num_users() > 0
                            && !net_fully_routed(ctx, net)
                    })
                    .collect();
                failed = failed_nets.len();
                // Ordinary nets had their in-loop chance; cleanup keeps const and global nets.
                if !cfg.skip_cleanup {
                    failed_nets.retain(|&n| {
                        resolve_source_wire(ctx, n)
                            .ok()
                            .flatten()
                            .map(|w| source_wire_const_value(ctx, w) != 0 || is_global_net(ctx, n))
                            .unwrap_or(false)
                    });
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
                // Const nets first: their lookup is cheap and deterministic, so
                // slow A* elsewhere never starves them.
                failed_nets.sort_by_key(|&n| {
                    let cv = resolve_source_wire(ctx, n)
                        .ok()
                        .flatten()
                        .map(|w| source_wire_const_value(ctx, w))
                        .unwrap_or(0);
                    if cv != 0 {
                        0
                    } else if is_global_net(ctx, n) {
                        1
                    } else {
                        2
                    }
                });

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
                        if cfg.verbose
                            && last_cleanup_report.elapsed() >= std::time::Duration::from_secs(60)
                        {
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

                        let mut sink_wires = collect_sink_wires(ctx, net);

                        let (sx, sy) = ctx.chipdb().tile_xy(source_wire.tile());
                        sink_wires.sort_by_key(|&sw| {
                            let (wx, wy) = ctx.chipdb().tile_xy(sw.tile());
                            (wx - sx).abs() + (wy - sy).abs()
                        });

                        let src_const = source_wire_const_value(ctx, source_wire);

                        let mut tree_wires: FxHashSet<WireId> = FxHashSet::default();
                        tree_wires.insert(source_wire);
                        for &w in ctx.net(net).wires().keys() {
                            tree_wires.insert(w);
                        }

                        let global = is_global_net(ctx, net);

                        let mut sink_routes = Vec::new();
                        // Const anchors are bound as leaves after apply so the
                        // validator's chain walk can terminate at them.
                        let mut const_anchors: FxHashSet<WireId> = FxHashSet::default();

                        for &sink_wire in &sink_wires {
                            // Each tile's switch matrix ties GND/VCC to a local
                            // wire one PIP from every const sink; using it avoids
                            // a chip-wide multi-source A*.
                            if src_const != 0 {
                                if let Some(pip) = find_local_const_pip(ctx, sink_wire, src_const) {
                                    let anchor = ctx.chipdb().pip_src_wire(pip);
                                    const_anchors.insert(anchor);
                                    tree_wires.insert(anchor);
                                    tree_wires.insert(sink_wire);
                                    sink_routes.push(SinkRoute {
                                        sink_wire,
                                        pips: vec![pip],
                                    });
                                    continue;
                                }
                            }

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

                            let trace_cleanup = crate::env::flag("EISENJOCH_RASTER_CLEANUP_TRACE");
                            let query = MazeQuery {
                                net,
                                src_wires: &tree_wires,
                                dst_wire: sink_wire,
                                wire_penalty: &wire_penalty,
                                bbox: Some(&cleanup_bbox),
                                lookahead: Some(&lookahead),
                                visit_limit: per_sink_limit,
                            };
                            let pips_opt = if trace_cleanup {
                                let (pips, trace) = astar_route_with_trace(ctx, &query);
                                if pips.is_none() {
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
                                pips
                            } else {
                                astar_route(ctx, &query)
                            };

                            match pips_opt {
                                Some(pips) => {
                                    for &pip in &pips {
                                        let dw = ctx.chipdb().pip_dst_wire(pip);
                                        tree_wires.insert(dw);
                                    }
                                    sink_routes.push(SinkRoute { sink_wire, pips });
                                }
                                None => {
                                    // Bump history along the corridor so later
                                    // iterations steer away from it.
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
                                    for &tile_idx in &corridor_tiles {
                                        let tile = tile_idx;
                                        let num_wires =
                                            ctx.chipdb().tile_type(tile).wires.get().len();
                                        for wi in 0..num_wires {
                                            let w = ctx
                                                .chipdb()
                                                .canonical_wire(WireId::new(tile, wi as i32));
                                            if corridor_nodes.insert(w) {
                                                *neg_state.wire_history.entry(w).or_insert(0.0) +=
                                                    0.5;
                                            }
                                        }
                                    }
                                    continue;
                                }
                            }
                        }

                        // Nothing routed means foreign nets block the corridor:
                        // rip up the blockers, reroute all, roll back on failure.
                        if sink_routes.is_empty()
                            && ctx.net(net).wires().is_empty()
                            && ripup_budget > 0
                            && scoped_ripup_route(
                                ctx,
                                net,
                                &wire_penalty,
                                &lookahead,
                                &mut ripup_budget,
                                &mut neg_state,
                            )
                        {
                            cleanup_routed += 1;
                            cleanup_ripups += 1;
                            continue;
                        }

                        if !sink_routes.is_empty() {
                            // A*-routed const sinks start at a switch-matrix const
                            // wire too; register those as anchors as well.
                            if src_const != 0 {
                                for sink in &sink_routes {
                                    if let Some(&first_pip) = sink.pips.first() {
                                        let anchor = ctx.chipdb().pip_src_wire(first_pip);
                                        if ctx.chipdb().wire_info(anchor).const_value == src_const {
                                            const_anchors.insert(anchor);
                                        }
                                    }
                                }
                            }

                            let plan = RoutePlan {
                                net,
                                source_wire,
                                sink_routes,
                            };
                            let apply_res = apply_route_plan(ctx, &plan);
                            if apply_res.is_ok() {
                                // Anchors are tile-local, so a conflict means two
                                // nets carry the same const value.
                                let mut anchor_conflict = false;
                                for &anchor in &const_anchors {
                                    if ctx
                                        .try_bind_wire_node(
                                            anchor,
                                            net,
                                            crate::common::PlaceStrength::Strong,
                                        )
                                        .is_err()
                                    {
                                        anchor_conflict = true;
                                        break;
                                    }
                                    ctx.design.net_edit(net).add_wire(
                                        anchor,
                                        None,
                                        crate::common::PlaceStrength::Strong,
                                    );
                                }
                                if anchor_conflict {
                                    unroute_net(ctx, net);
                                } else if net_fully_routed(ctx, net) {
                                    cleanup_routed += 1;
                                }
                            }
                        }
                    }

                    // Recount over the whole design: `routed` includes partial
                    // nets and sticky nets are not in `ordered_nets`, so an
                    // undercount would trip the `failed == 0` exit early.
                    failed = ctx
                        .design
                        .iter_net_indices()
                        .filter(|&n| {
                            let net = ctx.net(n);
                            net.is_alive()
                                && net.has_driver()
                                && net.num_users() > 0
                                && !net_fully_routed(ctx, n)
                        })
                        .count();
                    eprintln!(
                        "  A* cleanup: +{} fully-routed, {} still partial/failed",
                        cleanup_routed, failed,
                    );
                }
            }

            if failed == 0 {
                eprintln!("RasterRouter: all nets routed at pass {}, validating", iter);
                return validate_all_routed(ctx);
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
            cong.num_congested_tiles(),
        ))
    }
}
