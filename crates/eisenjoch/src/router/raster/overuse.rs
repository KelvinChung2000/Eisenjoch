//! The raster router's over-use mode (`RasterRouterCfg::overuse`): nets share
//! routing nodes under PathFinder prices that grow until sharing stops paying,
//! and the exclusive pass finishes whatever negotiation leaves.

use std::collections::hash_map::Entry;
use std::hash::BuildHasher;
use std::time::{Duration, Instant};

use rayon::prelude::*;
use rustc_hash::{FxBuildHasher, FxHashMap};

use super::census::{search_summary, Bins, Progress};
use super::ripup::explore_bbox;
use super::segment::{route_sink, H_WEIGHT};
use super::{
    add_path, needs_routing, net_deadline, pin_wires, route_nets_exclusive, sink_wires,
    sort_by_distance, wire_distance, RasterRouterCfg, NET_DEADLINE_BASE, PROGRESS_EVERY_NETS,
};
use crate::chipdb::{ChipDb, PipArc, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::{compute_bbox, BoundingBox};
use crate::netlist::NetId;
use crate::router::net::{
    apply_route_plan, is_global_net, is_taken, net_tree, resolve_source_wire,
    source_wire_const_value, RoutePlan, SinkRoute,
};
use crate::router::scope::RouteScope;
use crate::router::search::astar::{PathCost, PathCostModel};
use crate::router::RouterError;

/// Fixed-point scale on every term of the over-use cost model, so prices
/// below 1.0 survive the cast to integer `DelayT`.
const OVERUSE_COST_SCALE: DelayT = 16;

const RESERVED_WALL_COST: DelayT = DelayT::MAX / 4;
const MAX_ESCALATION_SHIFT: u8 = 3;
const MAX_MISS_LEVEL: u8 = 8;
const PAR_FRAC_RESOLUTION: u64 = 1000;
const COOLDOWN_PASS_MULT: f64 = 2.5;
const HIST_FLOOR: f32 = 0.01;
const HEAVY_OCC: u16 = 4;

/// The tuning knobs, each read from the environment.
struct Knobs {
    /// `EISENJOCH_ROUTE_PRESENT`: the first pass's price per net on a node.
    present: f32,
    /// `EISENJOCH_ROUTE_PRESENT_GROWTH`: factor on `present` per pass.
    growth: f32,
    /// `EISENJOCH_ROUTE_PRESENT_MAX`: bound on `present`, which uncapped grows until relative differences
    /// vanish. History carries the long-run separation.
    present_max: f32,
    /// `EISENJOCH_ROUTE_HIST_GAIN`: history per unit of over-use and pass.
    history_gain: f32,
    /// `EISENJOCH_ROUTE_HIST_DECAY`: per-pass history decay, applied before new
    /// excess lands, so history stays bounded and stale congestion fades.
    history_decay: f32,
    /// `EISENJOCH_ROUTE_ESC_GATE`: escalate only once over-used wires fall below
    /// this; under heavy contention escalated retries are costly and mostly fail.
    escalation_gate: usize,
    /// `EISENJOCH_ROUTE_H_PRICE`: heuristic scale per unit of price, restoring
    /// pruning at the cost of extra inadmissibility.
    heuristic_per_price: f32,
    /// `EISENJOCH_ROUTE_H_MAX`: bound on the heuristic scale. Too large a scale hides detours and
    /// negotiation stalls.
    heuristic_max: f32,
    /// `EISENJOCH_ROUTE_NEG_WALL`: negotiation wall budget in seconds; on expiry commit best-effort.
    wall: Duration,
    /// `EISENJOCH_ROUTE_PAR`: plan in parallel against occupancy frozen per
    /// chunk; plans never bind here, so only staleness is traded.
    parallel: bool,
    /// `EISENJOCH_ROUTE_PAR_FRAC`: replan a (net, pass)-hashed fraction of dirty
    /// nets so colliding nets under frozen costs don't move in lockstep.
    parallel_fraction: f32,
    /// `EISENJOCH_ROUTE_PAR_CHUNK`: usage applies between chunks, bounding
    /// staleness; whole-pass frozen costs barely drain over-use.
    parallel_chunk: usize,
    /// `EISENJOCH_ROUTE_SINGLE_MOVER`: nets claim wires in a fixed order and only
    /// the net finding a wire already claimed replans, so contested nodes keep
    /// an incumbent instead of both owners fleeing and re-colliding.
    single_mover: bool,
}

impl Knobs {
    fn from_env() -> Self {
        let number = |name: &str, default: f32| crate::env::var(name).unwrap_or(default);
        Self {
            present: number("EISENJOCH_ROUTE_PRESENT", 0.5),
            growth: number("EISENJOCH_ROUTE_PRESENT_GROWTH", 1.4),
            present_max: number("EISENJOCH_ROUTE_PRESENT_MAX", 8.0),
            history_gain: number("EISENJOCH_ROUTE_HIST_GAIN", 1.0),
            history_decay: number("EISENJOCH_ROUTE_HIST_DECAY", 0.9),
            escalation_gate: number("EISENJOCH_ROUTE_ESC_GATE", 1_500_000.0) as usize,
            heuristic_per_price: number("EISENJOCH_ROUTE_H_PRICE", 0.5),
            heuristic_max: number("EISENJOCH_ROUTE_H_MAX", 6.0),
            wall: Duration::from_secs_f32(number("EISENJOCH_ROUTE_NEG_WALL", 1800.0)),
            parallel: crate::env::flag("EISENJOCH_ROUTE_PAR"),
            parallel_fraction: number("EISENJOCH_ROUTE_PAR_FRAC", 0.5),
            parallel_chunk: number("EISENJOCH_ROUTE_PAR_CHUNK", 4096.0) as usize,
            single_mover: crate::env::flag("EISENJOCH_ROUTE_SINGLE_MOVER"),
        }
    }
}

/// The routing nodes that plans have used, under compact indices, so demand and
/// history are flat vectors sized by the design rather than the device.
#[derive(Default)]
struct UsedNodes {
    indices: FxHashMap<WireId, u32>,
    wires: Vec<WireId>,
    demand: Vec<u16>,
    history: Vec<f32>,
}

impl UsedNodes {
    fn intern(&mut self, wire: WireId) -> u32 {
        *self.indices.entry(wire).or_insert_with(|| {
            let index = u32::try_from(self.wires.len()).expect("more than u32::MAX routed nodes");
            self.wires.push(wire);
            self.demand.push(0);
            self.history.push(0.0);
            index
        })
    }

    /// The nodes `plan` occupies, each once, so a net adds one unit of demand per node.
    fn nodes_of(&mut self, chipdb: &ChipDb, plan: &RoutePlan) -> Vec<u32> {
        let mut nodes = Vec::with_capacity(1 + plan.sink_routes.len());
        nodes.push(self.intern(plan.source_wire));
        for route in &plan.sink_routes {
            nodes.push(self.intern(route.sink_wire));
            for &pip in &route.pips {
                nodes.push(self.intern(chipdb.pip_dst_wire(pip)));
            }
        }
        nodes.sort_unstable();
        nodes.dedup();
        nodes
    }

    fn occupy(&mut self, nodes: &[u32]) {
        for &node in nodes {
            let demand = &mut self.demand[node as usize];
            *demand = demand.saturating_add(1);
        }
    }

    fn release(&mut self, nodes: &[u32]) {
        for &node in nodes {
            let demand = &mut self.demand[node as usize];
            *demand = demand.saturating_sub(1);
        }
    }

    /// Whether some node of `nodes` has another user.
    fn is_shared(&self, nodes: &[u32]) -> bool {
        nodes.iter().any(|&node| self.demand[node as usize] > 1)
    }

    fn price(&self, wire: WireId, present: f32) -> f32 {
        self.indices.get(&wire).map_or(0.0, |&index| {
            let index = index as usize;
            present * f32::from(self.demand[index]) + self.history[index]
        })
    }
}

/// Prices shared nodes at `present × occupancy + history`. Foreign BEL-pin
/// reservations stay hard walls: a pin's node can only be displaced, not
/// priced out.
struct OveruseCostModel<'a> {
    net: NetId,
    bbox: Option<&'a BoundingBox>,
    nodes: &'a UsedNodes,
    pin_owner: &'a FxHashMap<WireId, NetId>,
    present: f32,
    /// Heuristic multiplier ≥ 1.0, scaled with the price level: prices inflate
    /// g but not the manhattan h, so without it pruning decays as prices grow.
    heuristic_scale: f32,
}

impl PathCostModel for OveruseCostModel<'_> {
    fn pip_cost(&self, _ctx: &Context, _arc: &PipArc) -> DelayT {
        OVERUSE_COST_SCALE
    }

    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        if self
            .pin_owner
            .get(&wire)
            .is_some_and(|&owner| owner != self.net)
        {
            return RESERVED_WALL_COST;
        }
        let price = self.nodes.price(wire, self.present);
        (price * OVERUSE_COST_SCALE as f32).round() as DelayT
    }

    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        let distance = wire_distance(ctx.chipdb(), wire, dst) as f32;
        let estimate =
            distance * H_WEIGHT as f32 * self.heuristic_scale * OVERUSE_COST_SCALE as f32;
        PathCost::from(estimate as DelayT)
    }

    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        is_taken(ctx, wire, self.net)
    }

    fn bboxes(&self) -> &[BoundingBox] {
        self.bbox.map_or(&[], std::slice::from_ref)
    }
}

/// How the searches of one pass run.
#[derive(Clone, Copy)]
struct PassSearch {
    heuristic_scale: f32,
    /// Retry a sink that the last passes missed with the visit cap doubled per miss (up to
    /// 8×) inside the wide explore bbox.
    escalate: bool,
}

/// `skipped` counts the missing sinks that the wall-clock deadline left untried, the
/// load-dependent part of a pass's outcome.
struct PlanOutcome {
    plan: RoutePlan,
    missing: Vec<WireId>,
    skipped: usize,
}

struct PlanEntry {
    plan: RoutePlan,
    nodes: Vec<u32>,
    missing: usize,
}

/// The nets that must replan, with the reasons the single-mover mode picked them for.
#[derive(Default)]
struct Movers {
    nets: Vec<NetId>,
    /// By node index, the nodes an incumbent keeps. A node that this pass uses first has no entry.
    claimed: Vec<bool>,
    contested: usize,
    missing: usize,
    without_plan: usize,
}

impl Movers {
    fn is_claimed(&self, node: u32) -> bool {
        self.claimed.get(node as usize).is_some_and(|&held| held)
    }
}

#[derive(Default)]
struct ReplanTally {
    unchanged: usize,
    skipped: usize,
}

struct Negotiation<'a> {
    ctx: &'a Context,
    cfg: &'a RasterRouterCfg,
    knobs: Knobs,
    /// Highest fanout first.
    nets: Vec<NetId>,
    pin_owner: FxHashMap<WireId, NetId>,
    nodes: UsedNodes,
    plans: FxHashMap<NetId, PlanEntry>,
    /// Passes in a row that missed a sink.
    miss_levels: FxHashMap<(NetId, WireId), u8>,
    /// Passes in a row that replanned a net.
    streaks: FxHashMap<NetId, usize>,
    present: f32,
    /// Mean price paid per used node, which scales the next pass's heuristic.
    mean_penalty: f32,
    overused: usize,
    last_pass_secs: f64,
    start: Instant,
}

impl<'a> Negotiation<'a> {
    /// The pin reservations mirror those of the exclusive passes but bind nothing. The const and
    /// global nets take no part, as the cleanup of the exclusive passes owns their routing.
    fn new(ctx: &'a Context, cfg: &'a RasterRouterCfg, scope: &RouteScope) -> Self {
        let knobs = Knobs::from_env();
        log::info!(
            "RasterRouter[overuse]: {} nets, present={} growth={} hist_gain={}",
            scope.nets().len(),
            knobs.present,
            knobs.growth,
            knobs.history_gain,
        );
        let mut pin_owner = FxHashMap::default();
        let mut conflicts = 0usize;
        for (wire, net) in pin_wires(ctx, scope.nets()) {
            conflicts += usize::from(*pin_owner.entry(wire).or_insert(net) != net);
        }
        log::info!(
            "RasterRouter[overuse]: {} reserved pin wires ({conflicts} conflicts)",
            pin_owner.len(),
        );

        let mut nets = scope.nets().to_vec();
        nets.retain(|&net| {
            matches!(resolve_source_wire(ctx, net), Ok(Some(wire)) if source_wire_const_value(ctx, wire) == 0)
                && !is_global_net(ctx, net)
                && needs_routing(ctx, net)
        });
        nets.sort_by_key(|&net| (usize::MAX - ctx.net(net).num_users(), net));
        Self {
            ctx,
            cfg,
            present: knobs.present,
            knobs,
            nets,
            pin_owner,
            nodes: UsedNodes::default(),
            plans: FxHashMap::default(),
            miss_levels: FxHashMap::default(),
            streaks: FxHashMap::default(),
            mean_penalty: 0.0,
            overused: usize::MAX,
            last_pass_secs: 0.0,
            start: Instant::now(),
        }
    }

    fn run(&mut self) {
        for pass in 0..self.cfg.max_iterations {
            let mut movers = self.movers(pass);
            if movers.nets.is_empty() {
                return;
            }
            self.keep_fraction(pass, &mut movers.nets);
            if movers.nets.is_empty() {
                self.raise_present();
                continue;
            }
            let elapsed = self.start.elapsed();
            if elapsed >= self.knobs.wall {
                log::info!(
                    "RasterRouter[overuse]: negotiation wall budget spent at pass {pass}, committing"
                );
                return;
            }
            let price_level = self.present + self.mean_penalty;
            let search = PassSearch {
                heuristic_scale: (1.0 + self.knobs.heuristic_per_price * price_level)
                    .min(self.knobs.heuristic_max),
                escalate: self.escalates(self.knobs.wall.as_secs_f64() - elapsed.as_secs_f64()),
            };
            let pass_start = Instant::now();
            let tally = self.replan(pass, &movers.nets, search);
            let missing = self.settle(pass, movers.nets.len(), search.escalate, pass_start);
            self.log_movers(pass, &movers, &tally);
            self.last_pass_secs = pass_start.elapsed().as_secs_f64();
            self.raise_present();
            if self.overused == 0 && missing == 0 {
                log::info!("RasterRouter[overuse]: negotiation converged at pass {pass}");
                return;
            }
        }
    }

    fn raise_present(&mut self) {
        self.present = (self.present * self.knobs.growth).min(self.knobs.present_max);
    }

    fn movers(&self, pass: usize) -> Movers {
        let mut movers = Movers::default();
        if pass == 0 {
            movers.nets.clone_from(&self.nets);
            return movers;
        }
        if !self.knobs.single_mover {
            let is_dirty =
                |entry: &PlanEntry| entry.missing > 0 || self.nodes.is_shared(&entry.nodes);
            let nets = self.nets.iter().copied();
            movers.nets = nets
                .filter(|net| self.plans.get(net).is_none_or(is_dirty))
                .collect();
            return movers;
        }
        movers.claimed.resize(self.nodes.wires.len(), false);
        for &net in &self.nets {
            let reason = match self.plans.get(&net) {
                None => &mut movers.without_plan,
                Some(entry) if entry.nodes.iter().any(|&node| movers.is_claimed(node)) => {
                    &mut movers.contested
                }
                Some(entry) if entry.missing > 0 => &mut movers.missing,
                Some(entry) => {
                    for &node in &entry.nodes {
                        movers.claimed[node as usize] = true;
                    }
                    continue;
                }
            };
            *reason += 1;
            movers.nets.push(net);
        }
        movers
    }

    /// Keeps the hashed share of `nets` that a parallel pass replans.
    fn keep_fraction(&self, pass: usize, nets: &mut Vec<NetId>) {
        let fraction = self.knobs.parallel_fraction;
        if !self.knobs.parallel || fraction >= 1.0 || pass == 0 {
            return;
        }
        let bound = (fraction * PAR_FRAC_RESOLUTION as f32) as u64;
        nets.retain(|&net| FxBuildHasher.hash_one((net, pass)) % PAR_FRAC_RESOLUTION < bound);
    }

    /// Whether this pass escalates. Escalation reinflates over-use, so near the wall it yields to
    /// cheap passes and commit lands on a settled state, except in parallel, where the window
    /// flip-flops between pass kinds.
    fn escalates(&self, remaining_secs: f64) -> bool {
        if self.overused >= self.knobs.escalation_gate {
            return false;
        }
        let is_cooling_down = !self.knobs.parallel
            && self.last_pass_secs > 0.0
            && remaining_secs < COOLDOWN_PASS_MULT * self.last_pass_secs;
        if is_cooling_down {
            log::info!(
                "RasterRouter[overuse]: {remaining_secs:.0}s wall left, escalation cooling down for commit"
            );
        }
        !is_cooling_down
    }

    /// Withdraws and replans `nets` chunk by chunk, each chunk against the demand of the chunks
    /// before it. The results land in input order, so node indices stay deterministic.
    fn replan(&mut self, pass: usize, nets: &[NetId], search: PassSearch) -> ReplanTally {
        let is_parallel = self.knobs.parallel;
        let chunk_len = if is_parallel {
            self.knobs.parallel_chunk.max(1)
        } else {
            1
        };
        let mut tally = ReplanTally::default();
        let mut progress = Progress::new(self.cfg.verbose && !is_parallel);
        for (done, chunk) in (1..).zip(nets.chunks(chunk_len)) {
            for net in chunk {
                if let Some(entry) = self.plans.get(net) {
                    self.nodes.release(&entry.nodes);
                }
            }
            let outcomes: Vec<PlanOutcome> = if is_parallel {
                chunk
                    .par_iter()
                    .map(|&net| self.plan_net(net, search))
                    .collect()
            } else {
                chunk
                    .iter()
                    .map(|&net| self.plan_net(net, search))
                    .collect()
            };
            for outcome in outcomes {
                self.adopt(outcome, &mut tally);
            }
            if let Some(seconds) = progress.due(done % PROGRESS_EVERY_NETS == 0) {
                log::info!(
                    "  neg pass {pass} progress: {done}/{} nets, {seconds:.1}s, {:.2} nets/s  astar:{}",
                    nets.len(),
                    done as f64 / seconds,
                    search_summary(),
                );
            }
        }
        tally
    }

    /// Plan one net under congestion pricing; missing sinks keep it dirty next pass.
    fn plan_net(&self, net: NetId, search: PassSearch) -> PlanOutcome {
        let (ctx, cfg) = (self.ctx, self.cfg);
        let source_wire = resolve_source_wire(ctx, net)
            .ok()
            .flatten()
            .expect("only nets with a source wire negotiate");
        let mut sinks = sink_wires(ctx, net);
        sort_by_distance(ctx.chipdb(), source_wire, &mut sinks);
        let bbox = (cfg.bbox_margin > 0).then(|| compute_bbox(ctx, net, cfg.bbox_margin));
        let mut wide_bbox: Option<BoundingBox> = None;
        let deadline = net_deadline(NET_DEADLINE_BASE, sinks.len());

        let mut tree = net_tree(ctx, net, source_wire);
        let mut sink_routes = Vec::new();
        let mut missing = Vec::new();
        let mut skipped = 0usize;
        for sink_wire in sinks {
            if Instant::now() > deadline {
                missing.push(sink_wire);
                skipped += 1;
                continue;
            }
            if tree.contains(&sink_wire) {
                sink_routes.push(SinkRoute::held(sink_wire));
                continue;
            }
            let miss_level = self.miss_levels.get(&(net, sink_wire)).copied();
            let (bbox, visit_limit) = match miss_level.filter(|_| search.escalate) {
                Some(level) => (
                    Some(&*wide_bbox.get_or_insert_with(|| explore_bbox(ctx, net))),
                    cfg.sink_visit_limit
                        .map(|limit| limit << level.min(MAX_ESCALATION_SHIFT)),
                ),
                None => (bbox.as_ref(), cfg.sink_visit_limit),
            };
            let model = OveruseCostModel {
                net,
                bbox,
                nodes: &self.nodes,
                pin_owner: &self.pin_owner,
                present: self.present,
                heuristic_scale: search.heuristic_scale,
            };
            if let Some(pips) = route_sink(ctx, &model, &tree, sink_wire, visit_limit).path {
                add_path(ctx.chipdb(), &mut tree, &pips, sink_wire);
                sink_routes.push(SinkRoute { sink_wire, pips });
            } else {
                missing.push(sink_wire);
            }
        }
        PlanOutcome {
            plan: RoutePlan {
                net,
                source_wire,
                sink_routes,
            },
            missing,
            skipped,
        }
    }

    fn adopt(&mut self, outcome: PlanOutcome, tally: &mut ReplanTally) {
        let net = outcome.plan.net;
        self.record_misses(&outcome);
        let entry = PlanEntry {
            nodes: self.nodes.nodes_of(self.ctx.chipdb(), &outcome.plan),
            plan: outcome.plan,
            missing: outcome.missing.len(),
        };
        self.nodes.occupy(&entry.nodes);
        tally.skipped += outcome.skipped;
        let previous = self.plans.get(&net);
        tally.unchanged += usize::from(previous.is_some_and(|old| old.nodes == entry.nodes));
        self.plans.insert(net, entry);
    }

    /// Decay, not clear, a routed sink's miss level: a recovered sink dropped
    /// straight to the cheap cap re-strands under the now-higher prices.
    fn record_misses(&mut self, outcome: &PlanOutcome) {
        let net = outcome.plan.net;
        for route in &outcome.plan.sink_routes {
            if let Entry::Occupied(mut level) = self.miss_levels.entry((net, route.sink_wire)) {
                *level.get_mut() -= 1;
                if *level.get() == 0 {
                    level.remove();
                }
            }
        }
        for &sink_wire in &outcome.missing {
            let level = self.miss_levels.entry((net, sink_wire)).or_insert(0);
            *level = (*level + 1).min(MAX_MISS_LEVEL);
        }
    }

    /// Ages the history, adds this pass's over-use to it and returns how many sinks are missing.
    /// `top1%` is the share of over-use in the worst 1% of tiles: low is smeared, high a wall.
    fn settle(&mut self, pass: usize, replanned: usize, escalated: bool, start: Instant) -> usize {
        let mut max_demand = 0u16;
        let mut penalty_sum = 0f64;
        let mut used = 0usize;
        let shared = Bins::new(2, [2, 3, usize::MAX]);
        let mut overused_by_tile: FxHashMap<i32, usize> = FxHashMap::default();
        self.overused = 0;
        let nodes = &mut self.nodes;
        for ((&demand, history), wire) in nodes
            .demand
            .iter()
            .zip(&mut nodes.history)
            .zip(&nodes.wires)
        {
            if *history > 0.0 {
                *history *= self.knobs.history_decay;
                if *history < HIST_FLOOR {
                    *history = 0.0;
                }
            }
            if demand > 0 {
                penalty_sum += f64::from(self.present * f32::from(demand) + *history);
                used += 1;
            }
            if demand > 1 {
                self.overused += 1;
                shared.add(usize::from(demand), 1);
                *overused_by_tile.entry(wire.tile()).or_insert(0) += 1;
                *history += f32::from(demand - 1) * self.knobs.history_gain;
                max_demand = max_demand.max(demand);
            }
        }
        self.mean_penalty = (penalty_sum / used.max(1) as f64) as f32;

        let mut tile_counts: Vec<usize> = overused_by_tile.into_values().collect();
        tile_counts.sort_unstable_by(|a, b| b.cmp(a));
        let worst_tiles = (tile_counts.len() / 100).max(1);
        let worst_overused: usize = tile_counts.iter().take(worst_tiles).sum();
        let missing = self.plans.values().map(|entry| entry.missing).sum();
        log::info!(
            "RasterRouter[overuse] pass {pass}: replanned={replanned} overused_wires={} max_occ={max_demand} missing_sinks={missing} escalated={} esc_on={escalated} present={:.2} mean_pen={:.2} occ[{shared}] tiles={} top1%={:.1}% {:.1}s (total {:.1}s)",
            self.overused,
            self.miss_levels.len(),
            self.present,
            self.mean_penalty,
            tile_counts.len(),
            worst_overused as f64 / self.overused.max(1) as f64 * 100.0,
            start.elapsed().as_secs_f64(),
            self.start.elapsed().as_secs_f64(),
        );
        missing
    }

    /// Logs why the nets of this pass moved and which nets stay on heavily shared nodes.
    fn log_movers(&mut self, pass: usize, movers: &Movers, tally: &ReplanTally) {
        let mut on_claimed = 0usize;
        let mut on_shared = 0usize;
        for &node in movers.nets.iter().flat_map(|net| &self.plans[net].nodes) {
            if movers.is_claimed(node) {
                on_claimed += 1;
            } else if self.nodes.is_shared(&[node]) {
                on_shared += 1;
            }
        }

        let streak_before = |net: &NetId| self.streaks.get(net).copied().unwrap_or(0);
        let moved_again = movers.nets.iter().filter(|net| streak_before(net) > 0);
        let moved_again = moved_again.count();
        let streaks = movers.nets.iter().map(|net| (*net, streak_before(net) + 1));
        self.streaks = streaks.collect();
        let streak = Bins::new(1, [1, 4, 14, usize::MAX]);
        for &length in self.streaks.values() {
            streak.add(length, 1);
        }

        let heavy_by_fanout = Bins::new(1, [1, 4, 16, 64, usize::MAX]);
        for (&net, entry) in &self.plans {
            let is_heavy = |&&node: &&u32| self.nodes.demand[node as usize] >= HEAVY_OCC;
            let heavy = entry.nodes.iter().filter(is_heavy).count();
            heavy_by_fanout.add(self.ctx.net(net).num_users(), heavy);
        }
        let percent = |count: usize| 100.0 * count as f64 / movers.nets.len() as f64;
        log::info!(
            "RasterRouter[overuse] diag pass {pass}: movers[contested={} missing={} noplan={}] overlap_prev={:.1}% unchanged={:.1}% mover_wires[claimed={on_claimed} shared={on_shared}] streak[{streak}] occ4_fanout[{heavy_by_fanout}] deadline_miss={}",
            movers.contested,
            movers.missing,
            movers.without_plan,
            percent(moved_again),
            percent(tally.unchanged),
            tally.skipped,
        );
    }

    /// The plans in the order to commit them: those that share no node and so cannot conflict
    /// first, by net within each group.
    fn into_plans(self) -> Vec<PlanEntry> {
        let mut plans: Vec<PlanEntry> = self.plans.into_values().collect();
        plans.sort_by_key(|entry| (self.nodes.is_shared(&entry.nodes), entry.plan.net));
        plans
    }
}

/// PathFinder pass loop: plans live in router state and may share wires;
/// each pass replans the nets on shared wires under rising prices. Plans then
/// commit greedily, and the exclusive passes take the const, clock and unfinished nets and
/// those that lost a wire.
pub(super) fn route_nets_overuse(
    ctx: &mut Context,
    cfg: &RasterRouterCfg,
    scope: &RouteScope,
) -> Result<(), RouterError> {
    let mut negotiation = Negotiation::new(ctx, cfg, scope);
    negotiation.run();
    let start = negotiation.start;
    let mut committed = 0usize;
    let mut partial = 0usize;
    let mut conflicts = 0usize;
    for entry in negotiation.into_plans() {
        if entry.plan.sink_routes.is_empty() {
            continue;
        }
        if apply_route_plan(ctx, &entry.plan).is_ok() {
            committed += 1;
            partial += usize::from(entry.missing > 0);
        } else {
            conflicts += 1;
        }
    }
    log::info!(
        "RasterRouter[overuse]: committed={committed} ({partial} partial) conflicts={conflicts} {:.1}s total",
        start.elapsed().as_secs_f64(),
    );

    let is_unfinished = |net: &&NetId| needs_routing(ctx, **net);
    log::info!(
        "RasterRouter[overuse]: {} nets to the exclusive finisher",
        scope.nets().iter().filter(is_unfinished).count(),
    );
    route_nets_exclusive(ctx, cfg, scope)
}
