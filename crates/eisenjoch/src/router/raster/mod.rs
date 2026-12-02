//! Router3: Gupta-Sproull raster router with beam-search PIP walking.
//!
//! Uses the Gupta-Sproull anti-aliased line drawing algorithm to establish a
//! tile corridor, then walks the actual PIP graph with a greedy beam search
//! scored by timing (progress toward sink / PIP delay). Long wires naturally
//! win because they cover many tiles for one PIP traversal.
//!
//! Iterates with congestion feedback. Intended for fast wirelength estimation.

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

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct RasterRouterCfg {
    pub max_iterations: usize,
    pub initial_cong_weight: f32,
    pub cong_growth: f32,
    pub filter_radius: f32,
    pub beam_width: usize,
    pub max_beam_steps: usize,
    /// Margin (in tiles) around each net's bounding box for A* pruning.
    /// 0 disables bbox pruning (search the whole chip).
    pub bbox_margin: i32,
    /// If true, use pure greedy line-walk instead of beam search.
    pub use_greedy: bool,
    /// Per-sink A* pop budget. `None` defers to the kernel default, which on
    /// FPGA01 lets a doomed sink spend ~214k pops, 44x a successful one and
    /// over half the router's total pops. A flat cap trades those for sinks
    /// that would have been found late in the search.
    pub sink_visit_limit: Option<usize>,
    /// Same budget for the per-iteration cleanup A*, which the pass-0 cap does
    /// not reach. `None` keeps the derived default.
    pub cleanup_visit_limit: Option<usize>,
    /// Same budget for the exclusive finisher's per-sink A*. The flat cap that
    /// makes negotiation tractable starves the finisher: every one of its 20477
    /// lost sinks exits on `VisitLimit`, and 95% of them sit 16 or more tiles
    /// from the nearest wire already in their own tree. `None` restores the
    /// derived default, which scales as the square of that same tree distance.
    pub finish_visit_limit: Option<usize>,
    /// Base of the finisher's per-net wall-clock budget, before the 10ms per
    /// sink it adds. `None` removes the deadline, leaving `finish_visit_limit`
    /// as the only bound; a larger pop budget pushes per-sink cost up by the
    /// same factor, so a fixed wall would abandon sinks the budget was raised
    /// to reach and measure the deadline instead.
    pub finish_net_deadline: Option<std::time::Duration>,
    /// Drop the per-iteration cleanup stage and let the pass loop's tile
    /// congestion history carry the design on its own. Also unfreezes partial
    /// trees at the rip-up gate: they are preserved only so cleanup A* can
    /// extend them, so keeping that half without the other floors the unrouted
    /// count at however many partials pass 0 left.
    pub skip_cleanup: bool,
    /// Run the scoped rip-up sweep on every failed net at the end of each
    /// pass, and restrict the cleanup stage to its const and clock fast
    /// paths. The chip-scale cleanup A* recovers 1 ordinary net in 98 at
    /// 8.1s each; the sweep spends the budget on the mechanism behind 13 of
    /// cleanup's 14 recoveries instead.
    pub inloop_ripup: bool,
    /// PathFinder-style negotiation: wires may be over-subscribed within a
    /// pass, priced by present over-use and accumulated history, and plans
    /// live in router-owned state until no wire is shared, when they commit
    /// through `apply_route_plan`. Exclusive binding cannot converge on the
    /// FPGA01 residual — displacement has to chain (commit c8c34a7) — and
    /// over-use pricing is the mechanism that chains it.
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

// ---------------------------------------------------------------------------
// Router implementation
// ---------------------------------------------------------------------------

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

/// The exclusive-binding pass loop: every wire has at most one owner, plans
/// bind as they apply, and recovery is the cleanup stage. Also the finisher
/// for the over-use path, which hands it only const nets, clock nets and
/// whatever negotiation left unrouted.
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

        // Pre-reserve BEL-pin wires. Every alive net's driver output wire and
        // every sink (user) input wire is bound to its owning net before any
        // routing begins. This prevents one net's route from claiming a
        // routing node that includes another net's driver output — a common
        // failure mode on dense designs where sibling bus bits ('vert[2]' vs
        // 'vert[3]') had adjacent BEL outputs sharing a node. Beam search
        // already skips PIPs whose dst is owned by a different net, so
        // reserved pins naturally steer routes around them.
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
        // Temporarily disabled for diagnostic: pre-reservation binds whole
        // routing nodes and may block local routes in dense tiles.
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

        // Wire-level negotiation state (PathFinder-style).
        let neg_cfg = super::negotiation::NegotiationCfg::default();
        let mut neg_state = super::negotiation::NegotiationState::new(neg_cfg);

        // Pre-build lookahead for A* cleanup (reused across iterations).
        let lookahead = super::search::lookahead::Lookahead::build(ctx);

        // Scoped rip-up budget, shared across all passes within this run.
        let mut ripup_budget: u32 = MAX_RIPUP_ATTEMPTS_PER_RUN;

        // (net, sink) pairs whose wide-bbox unbound explore drained: the
        // unbound graph and the placement are fixed, so these stay
        // unreachable for the whole run and are never explored again.
        let mut inloop_dead: FxHashSet<(NetId, WireId)> = FxHashSet::default();

        // Iteration 0: route ALL nets (beam search).
        // Iterations 1+: selective rip-up of congested nets only (PathFinder-style).
        for iter in 0..cfg.max_iterations {
            let nets_to_route: Vec<NetId>;

            if iter == 0 {
                // First pass: route everything.
                nets_to_route = nets.to_vec();
                cong.reset_usage();
            } else {
                // Subsequent passes: rip up congested nets AND retry any net
                // whose routing tree is still empty (iter-0 bind-conflict or
                // beam-search failure). Empty-tree nets contribute no wire
                // usage so find_congested_nets can't surface them.
                let congested = neg_state.find_congested_nets(&ctx.design);
                // Sticky-rip-up gate: any net we've attempted to re-route in a
                // prior pass becomes "sticky" — its current routing tree is
                // preserved and the cleanup A* at the end of this pass tries
                // to extend it to the missing sinks. Conflict partners must
                // detour around the sticky net. Without this, the rip-up loop
                // tears down a partial tree (e.g. tree=853 on an IO-to-fabric
                // net), the next pass routes from scratch and fails on both
                // sinks, and the partial progress is permanently lost.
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
                // Collect retry candidates without mutating ctx. Nothing is
                // unrouted at this gate: partial trees are deliberately
                // preserved (see below) and empty ones have nothing to release,
                // so the former `to_unroute` list was always empty and its
                // `unroute_net` loop never ran.
                let mut partials_to_rip: Vec<NetId> = Vec::new();
                for idx in ctx.design.iter_net_indices() {
                    let n = ctx.net(idx);
                    if !n.is_alive() || !n.has_driver() || n.num_users() == 0 {
                        continue;
                    }
                    // `n` borrows ctx immutably and is not used past this point,
                    // so NLL already releases it before `net_fully_routed`.
                    // (An explicit `drop(n)` here was a no-op: `Net<'_>` is Copy.)
                    let empty = n.wires().is_empty();
                    if empty || !net_fully_routed(ctx, idx) {
                        if !empty && cfg.skip_cleanup {
                            // No cleanup stage to extend this partial, so the
                            // pass loop is its only remaining chance. Ripped up
                            // after this loop: `iter_net_indices` holds ctx
                            // immutably.
                            partials_to_rip.push(idx);
                            continue;
                        }
                        if !empty {
                            // Never rip up a partial tree at the gate. A
                            // partial is concrete progress (e.g. tree=853 on a
                            // long IO-to-fabric route) that cleanup A* can
                            // extend; rebuilding from empty under unchanged
                            // congestion just repeats whatever failure
                            // produced the partial. Track it for diagnostics.
                            neg_state.ever_seen_partial.insert(idx);
                            sticky_skipped += 1;
                            continue;
                        }
                        // Empty trees always get retried — there is nothing to
                        // preserve, and forcing a retry here is the only way
                        // they get bound at all (route_net_raster on iter 0
                        // failed → empty plan → no source bind).
                        to_retry.push(idx);
                    }
                }
                // Usage is read off `net.wires()`, so release it before the
                // unroute, matching the congested loop above.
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
                // Rebuild tile congestion from remaining (non-ripped-up) routes.
                cong.reset_usage();
                for &net in nets {
                    for &wire in ctx.net(net).wires().keys() {
                        cong.add_usage(wire.tile(), 1.0);
                    }
                }
                nets_to_route = to_retry;
            }

            // Sort nets: high-fanout first.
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

            // Split: high-fanout sequential, rest parallel.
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

            // Serialize low-fanout planning so each plan sees prior applies.
            // Parallel planning with par_iter() was racing: workers planned
            // independently through the same node, and the bind-conflict check
            // in apply_route_plan rejected >60% of plans. Sequential planning
            // lets each net observe current bindings via cong/ctx state.
            let mut routed = hf_routed;
            let mut failed = hf_nets.len() - hf_routed;

            // A pass over 105k low-fanout nets is sequential and can outlast an
            // hour, and the raster_fail print is capped at the first 100 ever,
            // so without this the pass is silent from net 100 to the end.
            // Cadence is wall time rather than net count alone: the pass rate is
            // only bounded above (105k nets unfinished in 5400s), and a count-only
            // trigger stays silent for the whole run if the rate is under 1 net/s.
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

            // Update wire-level negotiation state.
            neg_state.update_usage(&ctx.design);
            neg_state.update_history();
            neg_state.present_cost *= neg_state.cfg.present_cost_growth;
            neg_state.present_cost = neg_state.present_cost.min(8.0);

            let congested = cong.num_congested_tiles();
            let wire_congested = neg_state.count_congested_wires();
            let wl = routed as u64; // use routed count as proxy for quality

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

            // Cleanup pass: route every net that isn't fully routed —
            // empty-tree AND partial-tree alike. Iterate over ALL alive nets,
            // not just `ordered_nets`, so sticky nets (which bypass the rip-up
            // gate at iter>=1 and stay out of the routing loop) still get a
            // chance to have their missing sinks completed from their preserved
            // partial tree.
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
            // In-loop scoped rip-up: recover failed nets while the pass state
            // is live instead of leaving them to the cleanup stage, whose
            // chip-scale A* recovers 1 net in 98 at 8.1s each while 13 of its
            // 14 recoveries come from the scoped rip-up it gates behind that
            // A*. Each attempt either fully routes the net or rolls back to
            // the exact prior state, so partial trees survive a failed try.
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
                    // Twice the per-sink cap: the corridor was just emptied for
                    // this net, so a success should land well under the pass
                    // budget and anything beyond it is the doomed-search shape
                    // the cap exists to stop.
                    reroute_limit: cfg.sink_visit_limit.map(|v| v * 2).unwrap_or(100_000),
                };
                let mut victim_ledger: FxHashMap<NetId, u32> = FxHashMap::default();
                let mut stats = InloopStats::default();
                let t_sweep = std::time::Instant::now();
                let mut last_sweep_report = t_sweep;
                // Cheapest explores first: failures skew short-span, and the
                // wall budget below should be spent where attempts are
                // plentiful, not on a few wide-bbox stragglers.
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
                // Ordinary nets had their in-loop chance; only the cleanup
                // stage's deterministic const fast path and whole-chip global
                // search still earn their cost.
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
                // Ground truth, not the pass counter: `routed` counts a net
                // whose plan applied with sinks missing, so `failed` alone
                // undercounts by the number of partials.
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
                // Route const nets first: their per-sink lookup is O(1) and
                // deterministic, so we never lose a const net to the wall-clock
                // budget getting burned by a slow non-const A*.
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
                    // Build wire penalty from negotiation state for A* cost.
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
                    // The loop below ran 73 minutes on FPGA01's 41560 failed
                    // nets without printing anything, so its rate was unknown.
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

                        // Sort sinks nearest-first so the routing tree grows
                        // toward the destination, making subsequent A* calls cheaper.
                        let (sx, sy) = ctx.chipdb().tile_xy(source_wire.tile());
                        sink_wires.sort_by_key(|&sw| {
                            let (wx, wy) = ctx.chipdb().tile_xy(sw.tile());
                            (wx - sx).abs() + (wy - sy).abs()
                        });

                        let src_const = source_wire_const_value(ctx, source_wire);

                        let mut tree_wires: FxHashSet<WireId> = FxHashSet::default();
                        tree_wires.insert(source_wire);
                        // Seed the partial-routed tree so cleanup A* can reach
                        // unrouted sinks via the net's existing pip chain.
                        for &w in ctx.net(net).wires().keys() {
                            tree_wires.insert(w);
                        }

                        // A global net leaves its buffer on dedicated routing
                        // that can run far outside the sinks' box, so its
                        // searches get the whole chip (below). It starts from
                        // its own driver, so every route traces back to it.
                        let global = is_global_net(ctx, net);

                        let mut sink_routes = Vec::new();
                        // For constant nets, remember each sink's switch-matrix
                        // anchor (the `pip.src` whose `const_value` matches).
                        // These are registered as leaves after apply_route_plan
                        // so the validator's chain walk can terminate at them.
                        let mut const_anchors: FxHashSet<WireId> = FxHashSet::default();

                        for &sink_wire in &sink_wires {
                            // Constant-net fast path: each tile's switch matrix
                            // ties GND/VCC to a local wire reachable from every
                            // const-consuming sink via one PIP. Use that path
                            // directly — it's deterministic, O(|pips_uphill|),
                            // and avoids the multi-source A* heap blow-up that
                            // a chip-wide const pool would cause.
                            if src_const != 0 {
                                if let Some(pip) = find_local_const_pip(ctx, sink_wire, src_const) {
                                    let anchor = ctx.chipdb().pip_src_wire(pip);
                                    const_anchors.insert(anchor);
                                    // Let subsequent sinks see this anchor as
                                    // part of the routing tree so A* fallback
                                    // (if triggered) skips re-routing to it.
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

                            // Use multi-pip-hop expansion for long-distance
                            // sinks. Single-hop A* on IOB→interior routes
                            // wastes its visit budget wandering in the IOB
                            // column because the lookahead has no sample for
                            // IO wire types and every short-range hop looks
                            // equally promising. Two-hop expansion lets the
                            // heuristic see past the IOB wall.
                            let (sink_tx_early, sink_ty_early) =
                                ctx.chipdb().tile_xy(sink_wire.tile());
                            let manhattan = (sink_tx_early - sx).abs() + (sink_ty_early - sy).abs();

                            // Spatial bound: a bbox enclosing all of this net's
                            // BEL locations plus a margin scaled by the net's
                            // span. The bbox is finite but not small: FPGA01
                            // cleanup FAIL lines report bbox=[0,310]x[0,222],
                            // the whole chip, so the derived budget reaches the
                            // full 693k pops per search. `cleanup_visit_limit`
                            // overrides it; `None` keeps the derived default.
                            let cleanup_margin =
                                EXPLORE_BBOX_MARGIN_MIN.max(manhattan * EXPLORE_BBOX_SPAN_MULT);
                            // A global net's dedicated routing can leave the
                            // sinks' box far behind (a buffer at the chip's
                            // centre feeding one corner), so it searches the
                            // whole chip.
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
                                    // Partial routing: bump history for wires in the
                                    // rasterized corridor tiles so that subsequent
                                    // iterations route away from this congested region.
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
                                    // Once per node: history is keyed by node, and a
                                    // node crossing several corridor tiles is still
                                    // one conductor.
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

                        // Scoped rip-up: if normal A* cleanup routed nothing for
                        // this net, its corridor is occupied by other nets and
                        // the binding-aware cost model correctly refused to plan
                        // through them. Try ripping up the minimal blocker set
                        // (exploration A* identifies exactly which foreign nets
                        // need to move), then re-route both this net and each
                        // blocker. Full rollback on any cascade so the baseline
                        // is preserved.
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

                        // Apply the route if at least some sinks succeeded.
                        if !sink_routes.is_empty() {
                            // For A*-routed const sinks the first PIP's `src`
                            // is a switch-matrix const wire — gather those too
                            // so the validator accepts mixed local + A* const
                            // routes.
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
                                // Register const anchors as leaves so the
                                // validator's chain walk terminates there via
                                // the const_value match rule. Binding is
                                // idempotent per net; anchor wires are tile-
                                // local so cross-net conflicts only arise if
                                // two different nets carry the same const
                                // value (normally only one GND and one VCC
                                // net exist).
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

                    // Recompute remaining failures from ground truth: anything
                    // still partial after this cleanup pass should drive the
                    // next PathFinder iteration. Subtracting `cleanup_routed`
                    // from the prior `failed` undercounts when the first pass
                    // routed nets only partially (the per-sink loop applies a
                    // plan with missing sinks, leaving the net partial but
                    // counted as "routed").
                    // Count from the full design, not `ordered_nets`. Sticky
                    // nets (skipped at the gate) are not in `ordered_nets` but
                    // are still genuine failures if they aren't fully routed,
                    // and undercounting trips the `failed == 0` early-exit
                    // before they get more cleanup attempts.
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
