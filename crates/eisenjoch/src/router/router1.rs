//! Router1: A* rip-up and reroute router.
//!
//! Implements an A* routing algorithm with estimate-based pruning (matching
//! the C++ nextpnr router1 approach). Routes each net independently, then
//! detects congestion and rips up congested nets for rerouting with increased
//! penalties.

use crate::chipdb::WireId;
use crate::common::DelayT;
use crate::context::Context;
use crate::live::{LiveProgress, LiveRouting};
use crate::netlist::NetId;
use rustc_hash::{FxHashMap, FxHashSet};

use super::net::{
    apply_route_plan, collect_constant_source_wires, collect_routable_nets, collect_sink_wires,
    resolve_source_wire, source_wire_const_value, unroute_net, RoutePlan, SinkRoute,
};
use super::search::lookahead::Lookahead;
use super::search::query::{astar_route, MazeQuery};
use super::validate::find_congested_wires;
use super::RouterError;

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Configuration parameters for the Router1 algorithm.
#[derive(Debug, Clone)]
pub struct Router1Cfg {
    /// Maximum number of rip-up-and-reroute iterations.
    pub max_iterations: usize,
    /// Penalty added to a wire each time it is involved in congestion.
    pub rip_up_penalty: DelayT,
    /// Weight multiplier for congestion cost.
    pub congestion_weight: f64,
    /// Margin (in tiles) added around each net's bounding box for A* pruning.
    /// Set to 0 to disable bounding-box pruning.
    pub bb_margin: i32,
    /// Precision slack for estimate-based pruning. Candidates within this
    /// margin of the best estimate are kept. Higher = more exploration.
    pub estimate_precision: DelayT,
    /// Whether to emit verbose log messages.
    pub verbose: bool,
}

impl Default for Router1Cfg {
    fn default() -> Self {
        Self {
            max_iterations: 500,
            rip_up_penalty: 10,
            congestion_weight: 1.0,
            bb_margin: 3,
            estimate_precision: 50,
            verbose: false,
        }
    }
}

// ---------------------------------------------------------------------------
// Router state
// ---------------------------------------------------------------------------

/// Internal mutable state for the Router1 algorithm.
pub struct Router1State {
    pub wire_penalty: FxHashMap<WireId, DelayT>,
    pub wire_usage: FxHashMap<WireId, u32>,
    pub wire_nets: FxHashMap<WireId, FxHashSet<NetId>>,
}

impl Router1State {
    pub fn new() -> Self {
        Self {
            wire_penalty: FxHashMap::default(),
            wire_usage: FxHashMap::default(),
            wire_nets: FxHashMap::default(),
        }
    }
}

impl Default for Router1State {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

pub struct Router1;

impl super::Router for Router1 {
    type Config = Router1Cfg;

    fn route(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), super::RouterError> {
        let nets = collect_routable_nets(ctx);
        self.route_nets(ctx, cfg, &nets)
    }

    fn route_net(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        net: crate::netlist::NetId,
    ) -> Result<(), super::RouterError> {
        let wire_penalty = FxHashMap::default();
        let plan = compute_route_r1(
            ctx,
            net,
            &wire_penalty,
            cfg.bb_margin,
            cfg.estimate_precision,
            None,
        )?;
        commit_plan(ctx, &plan)
    }

    fn route_nets(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        nets: &[NetId],
    ) -> Result<(), super::RouterError> {
        use rayon::prelude::*;

        let mut state = Router1State::new();

        // Build lookahead table for A* heuristic.
        let lookahead = Lookahead::build(ctx);
        let lookahead = std::sync::Arc::new(lookahead);

        // Phase 1: Parallel initial route computation.
        let plans: Vec<Result<RoutePlan, RouterError>> = nets
            .par_iter()
            .map(|&net| {
                compute_route_r1(
                    &*ctx,
                    net,
                    &state.wire_penalty,
                    cfg.bb_margin,
                    cfg.estimate_precision,
                    Some(&lookahead),
                )
            })
            .collect();

        // Phase 2: Serial apply + build wire->net reverse index.
        for plan in plans {
            let plan = plan?;
            commit_plan(ctx, &plan)?;
            add_wire_usage(ctx, &mut state, plan.net);
        }

        // Phase 3: Rip-up-and-reroute loop.
        let net_set: FxHashSet<NetId> = nets.iter().copied().collect();
        for iter in 0..cfg.max_iterations {
            ctx.live_cancelled()?;
            if ctx.live_wanted() {
                ctx.publish_live(LiveProgress {
                    phase: "route",
                    iteration: Some(iter),
                    overused: Some(state.wire_usage.values().filter(|&&c| c > 1).count()),
                    routing: LiveRouting::Bound,
                });
            }
            let congested = find_congested_nets_fast(&state, &net_set);
            if congested.is_empty() {
                eprintln!("Router1: converged at iteration {}", iter);
                return Ok(());
            }

            if cfg.verbose || iter % 50 == 0 {
                let congested_wires = state.wire_usage.values().filter(|&&c| c > 1).count();
                eprintln!(
                    "Router1 iter {}: {} congested nets, {} congested wires",
                    iter,
                    congested.len(),
                    congested_wires,
                );
            }

            // Increase penalties for congested wires.
            let congested_wires: Vec<WireId> = state
                .wire_usage
                .iter()
                .filter_map(|(&w, &c)| (c > 1).then_some(w))
                .collect();
            for wire in &congested_wires {
                *state.wire_penalty.entry(*wire).or_insert(0) += cfg.rip_up_penalty;
            }

            // Rip up congested nets.
            for &net in &congested {
                remove_wire_usage(ctx, &mut state, net);
                unroute_net(ctx, net);
            }

            // Parallel reroute.
            let plans: Vec<Result<RoutePlan, RouterError>> = congested
                .par_iter()
                .map(|&net| {
                    compute_route_r1(
                        &*ctx,
                        net,
                        &state.wire_penalty,
                        cfg.bb_margin,
                        cfg.estimate_precision,
                        Some(&lookahead),
                    )
                })
                .collect();

            for plan in plans {
                let plan = plan?;
                commit_plan(ctx, &plan)?;
                add_wire_usage(ctx, &mut state, plan.net);
            }
        }

        let remaining = find_congested_nets_fast(&state, &net_set);
        if remaining.is_empty() {
            Ok(())
        } else {
            Err(RouterError::Congestion(cfg.max_iterations, remaining.len()))
        }
    }
}

// ---------------------------------------------------------------------------
// Single-net routing
// ---------------------------------------------------------------------------

pub fn route_net(
    ctx: &mut Context,
    net: NetId,
    wire_penalty: &FxHashMap<WireId, DelayT>,
) -> Result<(), RouterError> {
    let plan = compute_route_r1(ctx, net, wire_penalty, 0, 50, None)?;
    commit_plan(ctx, &plan)
}

/// Bind `plan`, or fail with the first wire another net already holds.
fn commit_plan(ctx: &mut Context, plan: &RoutePlan) -> Result<(), RouterError> {
    if !plan.source_wire.is_valid() {
        return Ok(());
    }
    apply_route_plan(ctx, plan).map_err(|wire| RouterError::CommitRejected {
        net: ctx.name_of(ctx.net(plan.net).name_id()).to_owned(),
        wire: ctx.chipdb().wire_name(wire).to_owned(),
    })
}

pub fn compute_route_r1(
    ctx: &Context,
    net: NetId,
    wire_penalty: &FxHashMap<WireId, DelayT>,
    bb_margin: i32,
    _estimate_precision: DelayT,
    lookahead: Option<&Lookahead>,
) -> Result<RoutePlan, RouterError> {
    let source_wire = match resolve_source_wire(ctx, net)? {
        Some(w) => w,
        None => {
            return Ok(RoutePlan {
                net,
                source_wire: WireId::INVALID,
                sink_routes: vec![],
            });
        }
    };

    let bbox = if bb_margin > 0 {
        Some(crate::metrics::compute_bbox(ctx, net, bb_margin))
    } else {
        None
    };

    let mut sink_wires = collect_sink_wires(ctx, net);
    // Sort sinks nearest-first so the routing tree grows toward the destination,
    // making subsequent A* calls cheaper.
    let chipdb = ctx.chipdb();
    let (src_x, src_y) = chipdb.tile_xy(source_wire.tile());
    sink_wires.sort_by_key(|&sw| {
        let (wx, wy) = chipdb.tile_xy(sw.tile());
        (wx - src_x).abs() + (wy - src_y).abs()
    });

    let mut tree_wires: FxHashSet<WireId> = FxHashSet::default();
    tree_wires.insert(source_wire);
    tree_wires.extend(ctx.net(net).wire_ids());

    let const_val = source_wire_const_value(ctx, source_wire);
    if const_val != 0 {
        let const_wires = collect_constant_source_wires(ctx, const_val);
        tree_wires.extend(const_wires);
    }

    let mut sink_routes = Vec::new();
    for sink_wire in sink_wires {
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
            bbox: bbox.as_ref(),
            lookahead,
            visit_limit: None,
        };
        match astar_route(ctx, &query) {
            Some(pips) => {
                for &pip in &pips {
                    tree_wires.insert(ctx.chipdb().pip_dst_wire(pip));
                }
                sink_routes.push(SinkRoute { sink_wire, pips });
            }
            None => {
                let net_name = ctx.net(net).name_id();
                let chipdb = ctx.chipdb();
                let (sx, sy) = chipdb.tile_xy(source_wire.tile());
                let (dx, dy) = chipdb.tile_xy(sink_wire.tile());
                println!(
                    "NO_PATH net={} src=({},{}) dst=({},{})",
                    ctx.name_of(net_name),
                    sx,
                    sy,
                    dx,
                    dy,
                );
                return Err(RouterError::NoPath(ctx.name_of(net_name).to_owned()));
            }
        }
    }

    Ok(RoutePlan {
        net,
        source_wire,
        sink_routes,
    })
}

// ---------------------------------------------------------------------------
// Congestion detection
// ---------------------------------------------------------------------------

fn add_wire_usage(ctx: &Context, state: &mut Router1State, net_idx: NetId) {
    let net = ctx.net(net_idx);
    if !net.is_alive() {
        return;
    }
    for &wire in net.wires().keys() {
        *state.wire_usage.entry(wire).or_default() += 1;
        state.wire_nets.entry(wire).or_default().insert(net_idx);
    }
}

fn remove_wire_usage(ctx: &Context, state: &mut Router1State, net_idx: NetId) {
    let net = ctx.net(net_idx);
    if !net.is_alive() {
        return;
    }
    for &wire in net.wires().keys() {
        if let Some(count) = state.wire_usage.get_mut(&wire) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                state.wire_usage.remove(&wire);
                state.wire_nets.remove(&wire);
            } else if let Some(nets) = state.wire_nets.get_mut(&wire) {
                nets.remove(&net_idx);
            }
        }
    }
}

fn find_congested_nets_fast(state: &Router1State, net_set: &FxHashSet<NetId>) -> Vec<NetId> {
    let mut nets = FxHashSet::default();
    for (&wire, &usage) in &state.wire_usage {
        if usage > 1 {
            if let Some(wire_nets) = state.wire_nets.get(&wire) {
                for &net in wire_nets {
                    if net_set.contains(&net) {
                        nets.insert(net);
                    }
                }
            }
        }
    }
    nets.into_iter().collect()
}

pub fn find_congested_nets(ctx: &Context) -> Vec<NetId> {
    let congested_wires = find_congested_wires(ctx);
    if congested_wires.is_empty() {
        return Vec::new();
    }

    let congested: FxHashSet<WireId> = congested_wires.iter().copied().collect();
    let mut nets = FxHashSet::default();

    for net_idx in ctx.design.iter_net_indices() {
        let net = ctx.net(net_idx);
        if !net.is_alive() {
            continue;
        }
        if net.wires().keys().any(|wire| congested.contains(wire)) {
            nets.insert(net_idx);
        }
    }

    nets.into_iter().collect()
}
