//! The raster router's over-use mode (`RasterRouterCfg::overuse`): nets share
//! routing nodes under PathFinder prices that grow until sharing stops paying,
//! and the exclusive pass finishes whatever negotiation leaves.

use crate::chipdb::{PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use rustc_hash::{FxHashMap, FxHashSet};

use super::ripup::explore_bbox;
use super::segment::{astar_probe, H_WEIGHT};
use super::{
    needs_routing, route_nets_exclusive, RasterRouterCfg, NET_DEADLINE_BASE_MS,
    NET_DEADLINE_PER_SINK_MS, PROGRESS_EVERY_NETS, PROGRESS_INTERVAL,
};
use crate::router::net::{
    apply_route_plan, collect_sink_wires, is_global_net, resolve_source_wire,
    source_wire_const_value, RoutePlan, SinkRoute,
};
use crate::router::search::astar::{
    astar_search, AStarOptions, PathCost, PathCostModel, VisitBudget,
};
use crate::router::validate::validate_all_routed;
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

struct Bitset {
    words: Vec<u64>,
}

impl Bitset {
    fn empty() -> Self {
        Self { words: Vec::new() }
    }

    fn with_len(len: usize) -> Self {
        Self {
            words: vec![0u64; len.div_ceil(64)],
        }
    }

    /// Indices past the sized length read as unset.
    fn contains(&self, i: usize) -> bool {
        self.words
            .get(i >> 6)
            .is_some_and(|word| word & (1u64 << (i & 63)) != 0)
    }

    fn insert(&mut self, i: usize) {
        self.words[i >> 6] |= 1u64 << (i & 63);
    }
}

/// Compact indices for the routing nodes plans have used, so occupancy and
/// history are flat vectors sized by the design rather than the device.
struct NodeTable {
    ids: FxHashMap<WireId, u32>,
    wires: Vec<WireId>,
}

impl NodeTable {
    fn new() -> Self {
        Self {
            ids: FxHashMap::default(),
            wires: Vec::new(),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.wires.len()
    }

    /// `None` means no plan has used the node: no occupancy, no history.
    #[inline]
    fn get(&self, w: WireId) -> Option<usize> {
        self.ids.get(&w).map(|&i| i as usize)
    }

    fn intern(&mut self, w: WireId) -> u32 {
        *self.ids.entry(w).or_insert_with(|| {
            let i = u32::try_from(self.wires.len()).expect("more than u32::MAX routed nodes");
            self.wires.push(w);
            i
        })
    }

    fn tile_of(&self, i: usize) -> i32 {
        self.wires[i].tile()
    }
}

/// Deduplicated node indices a plan occupies, so a net adds one unit of
/// demand per node. Interns new nodes and grows `occ` and `hist` to match.
fn plan_wire_indices(
    ctx: &Context,
    nt: &mut NodeTable,
    occ: &mut Vec<u16>,
    hist: &mut Vec<f32>,
    plan: &RoutePlan,
) -> Vec<u32> {
    let chipdb = ctx.chipdb();
    let mut v: Vec<u32> = Vec::with_capacity(1 + plan.sink_routes.len());
    v.push(nt.intern(plan.source_wire));
    for sr in &plan.sink_routes {
        v.push(nt.intern(sr.sink_wire));
        for &pip in &sr.pips {
            v.push(nt.intern(chipdb.pip_dst_wire(pip)));
        }
    }
    occ.resize(nt.len(), 0);
    hist.resize(nt.len(), 0.0);
    v.sort_unstable();
    v.dedup();
    v
}

/// Prices shared nodes at `present × occupancy + history`. Foreign BEL-pin
/// reservations stay hard walls: a pin's node can only be displaced, not
/// priced out.
struct OveruseCostModel<'a> {
    net: NetId,
    bbox: Option<&'a BoundingBox>,
    prices: &'a OverusePrices<'a>,
}

struct OverusePrices<'a> {
    nt: &'a NodeTable,
    occ: &'a [u16],
    hist: &'a [f32],
    pin_owner: &'a FxHashMap<WireId, NetId>,
    present: f32,
    /// Heuristic multiplier ≥ 1.0, scaled with the price level: prices inflate
    /// g but not the manhattan h, so without it pruning decays as prices grow.
    h_scale: f32,
}

impl<'a> PathCostModel for OveruseCostModel<'a> {
    fn pip_cost(&self, _ctx: &Context, _pip: PipId) -> DelayT {
        OVERUSE_COST_SCALE
    }

    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        let prices = self.prices;
        if let Some(&owner) = prices.pin_owner.get(&wire) {
            if owner != self.net {
                return RESERVED_WALL_COST;
            }
        }
        let Some(i) = prices.nt.get(wire) else {
            return 0;
        };
        let price = prices.present * prices.occ[i] as f32 + prices.hist[i];
        (price * OVERUSE_COST_SCALE as f32).round() as DelayT
    }

    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        let chipdb = ctx.chipdb();
        let (wx, wy) = chipdb.tile_xy(wire.tile());
        let (dx, dy) = chipdb.tile_xy(dst.tile());
        let m = ((wx - dx).abs() + (wy - dy).abs()) as f32;
        PathCost::from(
            (m * H_WEIGHT as f32 * self.prices.h_scale * OVERUSE_COST_SCALE as f32) as DelayT,
        )
    }

    fn bboxes(&self) -> &[BoundingBox] {
        match self.bbox {
            Some(bb) => std::slice::from_ref(bb),
            None => &[],
        }
    }
}

fn route_sink_overuse(
    ctx: &Context,
    model: &OveruseCostModel,
    src_wires: &FxHashSet<WireId>,
    dst_wire: WireId,
    sink_visit_limit: Option<usize>,
) -> Option<Vec<PipId>> {
    let opts = AStarOptions {
        visit_limit: VisitBudget::limit_or_scaled(sink_visit_limit),
        exhaustive: false,
        retain_trace: false,
        stop_on_first_touch: true,
    };
    let res = astar_search(ctx, model, src_wires, dst_wire, &opts);
    astar_probe::record(res.trace.exit, res.trace.visit_count, res.trace.max_visits);
    res.path
}

/// `deadline_missing` counts sinks skipped by the wall-clock deadline rather
/// than failed by A*, the load-dependent part of a pass's outcome.
struct PlanOutcome {
    plan: RoutePlan,
    missing: Vec<WireId>,
    deadline_missing: usize,
}

/// Plan one net under congestion pricing; missing sinks keep it dirty next
/// pass. With `escalate`, a sink in `consecutive_misses` retries with the visit
/// cap doubled per consecutive miss (up to 8×) inside the wide explore bbox.
fn plan_net_overuse(
    ctx: &Context,
    net: NetId,
    source_wire: WireId,
    prices: &OverusePrices,
    consecutive_misses: &FxHashMap<(NetId, WireId), u8>,
    escalate: bool,
    cfg: &RasterRouterCfg,
) -> PlanOutcome {
    let chipdb = ctx.chipdb();
    let sink_wires =
        collect_sink_wires(ctx, net).expect("RasterRouter::route_nets checked every sink wire");
    if sink_wires.is_empty() {
        return PlanOutcome {
            plan: RoutePlan {
                net,
                source_wire,
                sink_routes: Vec::new(),
            },
            missing: Vec::new(),
            deadline_missing: 0,
        };
    }

    let bbox = if cfg.bbox_margin > 0 {
        Some(crate::metrics::compute_bbox(ctx, net, cfg.bbox_margin))
    } else {
        None
    };
    // Lazy: most nets have no escalated sink.
    let mut net_wide_bbox: Option<BoundingBox> = None;

    let mut tree_wires: FxHashSet<WireId> = FxHashSet::default();
    tree_wires.insert(source_wire);

    let (src_x, src_y) = chipdb.tile_xy(source_wire.tile());
    let mut remaining_sinks: Vec<(WireId, i32, i32)> = sink_wires
        .iter()
        .map(|&w| {
            let (sx, sy) = chipdb.tile_xy(w.tile());
            (w, sx, sy)
        })
        .collect();
    remaining_sinks.sort_by_key(|&(_, sx, sy)| (sx - src_x).abs() + (sy - src_y).abs());

    let n_sinks = remaining_sinks.len();
    let net_deadline = std::time::Instant::now()
        + std::time::Duration::from_millis(
            NET_DEADLINE_BASE_MS + n_sinks as u64 * NET_DEADLINE_PER_SINK_MS,
        );

    let mut sink_routes = Vec::new();
    let mut missing: Vec<WireId> = Vec::new();
    let mut deadline_missing = 0usize;
    for (sink_wire, _, _) in remaining_sinks {
        if std::time::Instant::now() > net_deadline {
            missing.push(sink_wire);
            deadline_missing += 1;
            continue;
        }
        if tree_wires.contains(&sink_wire) {
            sink_routes.push(SinkRoute {
                sink_wire,
                pips: vec![],
            });
            continue;
        }
        let level = if escalate {
            consecutive_misses
                .get(&(net, sink_wire))
                .copied()
                .unwrap_or(0)
        } else {
            0
        };
        let (sink_bbox, sink_limit) = if level > 0 {
            if net_wide_bbox.is_none() {
                net_wide_bbox = Some(explore_bbox(ctx, net));
            }
            (
                net_wide_bbox.as_ref(),
                cfg.sink_visit_limit
                    .map(|v| v << level.min(MAX_ESCALATION_SHIFT)),
            )
        } else {
            (bbox.as_ref(), cfg.sink_visit_limit)
        };
        let model = OveruseCostModel {
            net,
            bbox: sink_bbox,
            prices,
        };
        match route_sink_overuse(ctx, &model, &tree_wires, sink_wire, sink_limit) {
            Some(pips) => {
                for &pip in &pips {
                    let dst = chipdb.pip_dst_wire(pip);
                    tree_wires.insert(dst);
                }
                tree_wires.insert(sink_wire);
                sink_routes.push(SinkRoute { sink_wire, pips });
            }
            None => missing.push(sink_wire),
        }
    }

    PlanOutcome {
        plan: RoutePlan {
            net,
            source_wire,
            sink_routes,
        },
        missing,
        deadline_missing,
    }
}

struct PlanEntry {
    plan: RoutePlan,
    idxs: Vec<u32>,
    missing: usize,
}

impl PlanEntry {
    fn shares_node(&self, occ: &[u16]) -> bool {
        self.idxs.iter().any(|&i| occ[i as usize] > 1)
    }

    fn is_dirty(&self, occ: &[u16]) -> bool {
        self.missing > 0 || self.shares_node(occ)
    }
}

/// Decay, not clear, a routed sink's miss level: a recovered sink dropped
/// straight to the cheap cap re-strands under the now-higher prices.
fn record_sink_outcomes(
    consecutive_misses: &mut FxHashMap<(NetId, WireId), u8>,
    net: NetId,
    plan: &RoutePlan,
    missing_sinks: &[WireId],
) {
    for sr in &plan.sink_routes {
        if let std::collections::hash_map::Entry::Occupied(mut e) =
            consecutive_misses.entry((net, sr.sink_wire))
        {
            let l = *e.get();
            if l <= 1 {
                e.remove();
            } else {
                e.insert(l - 1);
            }
        }
    }
    for &s in missing_sinks {
        let e = consecutive_misses.entry((net, s)).or_insert(0);
        *e = (*e + 1).min(MAX_MISS_LEVEL);
    }
}

/// PathFinder pass loop: plans live in router state and may share wires;
/// each pass replans the nets on shared wires under rising prices. Plans then
/// commit, and const, clock and unfinished nets go to the exclusive path.
pub(super) fn route_nets_overuse(
    ctx: &mut Context,
    cfg: &RasterRouterCfg,
    nets: &[NetId],
) -> Result<(), RouterError> {
    let env_f32 = |name: &str, default: f32| crate::env::var::<f32>(name).unwrap_or(default);
    let present0 = env_f32("EISENJOCH_ROUTE_PRESENT", 0.5);
    let growth = env_f32("EISENJOCH_ROUTE_PRESENT_GROWTH", 1.4);
    let hist_gain = env_f32("EISENJOCH_ROUTE_HIST_GAIN", 1.0);
    // EISENJOCH_ROUTE_ESC_GATE: escalate only once over-used wires fall below
    // this; under heavy contention escalated retries are costly and mostly fail.
    let esc_gate = env_f32("EISENJOCH_ROUTE_ESC_GATE", 1_500_000.0) as usize;
    // EISENJOCH_ROUTE_H_PRICE: heuristic scale per unit of price, restoring
    // pruning at the cost of extra inadmissibility.
    let h_price = env_f32("EISENJOCH_ROUTE_H_PRICE", 0.5);
    // EISENJOCH_ROUTE_NEG_WALL: negotiation wall budget; on expiry commit best-effort.
    let neg_wall = std::time::Duration::from_secs_f32(env_f32("EISENJOCH_ROUTE_NEG_WALL", 1800.0));
    // EISENJOCH_ROUTE_PAR: plan in parallel against occupancy frozen per
    // chunk; plans never bind ctx here, so only staleness is traded.
    let par_plan = crate::env::flag("EISENJOCH_ROUTE_PAR");
    // EISENJOCH_ROUTE_PRESENT_MAX: present saturates; uncapped it grows until
    // relative differences vanish. History carries the long-run separation.
    let present_max = env_f32("EISENJOCH_ROUTE_PRESENT_MAX", 8.0);
    // EISENJOCH_ROUTE_PAR_FRAC: replan a (net, pass)-hashed fraction of dirty
    // nets so colliding nets under frozen costs don't move in lockstep.
    let par_frac = env_f32("EISENJOCH_ROUTE_PAR_FRAC", 0.5);
    // EISENJOCH_ROUTE_HIST_DECAY: per-pass history decay, applied before new
    // excess lands, so history stays bounded and stale congestion fades.
    let hist_decay = env_f32("EISENJOCH_ROUTE_HIST_DECAY", 0.9);
    let h_scale_cap = env_f32("EISENJOCH_ROUTE_H_MAX", 6.0);
    // EISENJOCH_ROUTE_PAR_CHUNK: usage applies between chunks, bounding
    // staleness; whole-pass frozen costs barely drain over-use.
    let par_chunk = env_f32("EISENJOCH_ROUTE_PAR_CHUNK", 4096.0) as usize;
    // EISENJOCH_ROUTE_SINGLE_MOVER: nets claim wires in a fixed order and only
    // the net finding a wire already claimed replans, so contested nodes keep
    // an incumbent instead of both owners fleeing and re-colliding.
    let single_mover = crate::env::flag("EISENJOCH_ROUTE_SINGLE_MOVER");

    let mut nt = NodeTable::new();
    let mut occ: Vec<u16> = Vec::new();
    let mut hist: Vec<f32> = Vec::new();
    eprintln!(
        "RasterRouter[overuse]: {} nets, present={} growth={} hist_gain={}",
        nets.len(),
        present0,
        growth,
        hist_gain,
    );

    // Pin reservations mirror the exclusive pre-reserve but stay in router
    // state: nothing binds into ctx until commit.
    let mut pin_owner: FxHashMap<WireId, NetId> = FxHashMap::default();
    let mut reservation_conflicts = 0usize;
    for &net in nets {
        let n = ctx.net(net);
        if !n.is_alive() || !n.has_driver() {
            continue;
        }
        let mut pins: Vec<WireId> = Vec::new();
        if let Some(driver) = n.driver_cell_port() {
            if let Some(bel) = ctx.cell(driver.cell).bel() {
                if let Some(w) = bel.pin_wire(driver.port) {
                    pins.push(w.id());
                }
            }
        }
        for user in n.users() {
            if !user.is_valid() {
                continue;
            }
            if let Some(ubel) = ctx.cell(user.cell).bel() {
                if let Some(uw) = ubel.pin_wire(user.port) {
                    pins.push(uw.id());
                }
            }
        }
        for w in pins {
            match pin_owner.entry(w) {
                std::collections::hash_map::Entry::Vacant(e) => {
                    e.insert(net);
                }
                std::collections::hash_map::Entry::Occupied(e) => {
                    if *e.get() != net {
                        reservation_conflicts += 1;
                    }
                }
            }
        }
    }
    eprintln!(
        "RasterRouter[overuse]: {} reserved pin wires ({} conflicts)",
        pin_owner.len(),
        reservation_conflicts,
    );

    // Const and global nets go straight to the finisher, whose cleanup owns
    // their routing.
    let mut negotiable_nets: Vec<NetId> = Vec::new();
    for &net in nets {
        if let Ok(Some(w)) = resolve_source_wire(ctx, net) {
            if source_wire_const_value(ctx, w) == 0 && !is_global_net(ctx, net) {
                negotiable_nets.push(net);
            }
        }
    }
    negotiable_nets.sort_by_key(|&n| (usize::MAX - ctx.net(n).num_users(), n));

    let mut plans: FxHashMap<NetId, PlanEntry> = FxHashMap::default();
    let mut consecutive_misses: FxHashMap<(NetId, WireId), u8> = FxHashMap::default();
    let mut prev_overused = usize::MAX;
    let mut last_pass_secs = 0f64;
    let mut mean_pen = 0f32;
    let mut present = present0;
    let t_all = std::time::Instant::now();
    let mut prev_movers: FxHashSet<NetId> = FxHashSet::default();
    let mut yield_streak: FxHashMap<NetId, u32> = FxHashMap::default();

    for iter in 0..cfg.max_iterations {
        // Empty outside single-mover mode; kept for the pass diagnostics.
        let mut incumbent_claims = Bitset::empty();
        let mut mover_contested = 0usize;
        let mut mover_missing = 0usize;
        let mut mover_noplan = 0usize;
        let mut plan_unchanged = 0usize;
        let mut deadline_missing_total = 0usize;
        let dirty: Vec<NetId> = if iter == 0 {
            negotiable_nets.clone()
        } else if single_mover {
            incumbent_claims = Bitset::with_len(nt.len());
            let mut movers: Vec<NetId> = Vec::new();
            for &n in &negotiable_nets {
                let Some(e) = plans.get(&n) else {
                    mover_noplan += 1;
                    movers.push(n);
                    continue;
                };
                let contested = e
                    .idxs
                    .iter()
                    .any(|&i| incumbent_claims.contains(i as usize));
                if contested {
                    mover_contested += 1;
                    movers.push(n);
                } else if e.missing > 0 {
                    mover_missing += 1;
                    movers.push(n);
                } else {
                    for &i in &e.idxs {
                        incumbent_claims.insert(i as usize);
                    }
                }
            }
            movers
        } else {
            negotiable_nets
                .iter()
                .copied()
                .filter(|n| plans.get(n).is_none_or(|e| e.is_dirty(&occ)))
                .collect()
        };
        // Convergence is judged on the full dirty set; the fraction filter
        // below only spreads its replanning over passes.
        if dirty.is_empty() {
            break;
        }
        let to_route: Vec<NetId> = if par_plan && par_frac < 1.0 && iter > 0 {
            dirty
                .into_iter()
                .filter(|n| {
                    use std::hash::{Hash, Hasher};
                    let mut h = rustc_hash::FxHasher::default();
                    (*n, iter).hash(&mut h);
                    (h.finish() % PAR_FRAC_RESOLUTION)
                        < (par_frac * PAR_FRAC_RESOLUTION as f32) as u64
                })
                .collect()
        } else {
            dirty
        };
        if to_route.is_empty() {
            present = (present * growth).min(present_max);
            continue;
        }

        if t_all.elapsed() >= neg_wall {
            eprintln!(
                "RasterRouter[overuse]: negotiation wall budget spent at pass {}, committing",
                iter
            );
            break;
        }
        // Escalation reinflates over-use, so near the wall it yields to cheap
        // passes and commit lands on a settled state.
        let remaining = neg_wall.as_secs_f64() - t_all.elapsed().as_secs_f64();
        // In parallel the window flip-flops between pass kinds.
        let seq_commit_cooldown =
            !par_plan && last_pass_secs > 0.0 && remaining < COOLDOWN_PASS_MULT * last_pass_secs;
        if seq_commit_cooldown && prev_overused < esc_gate {
            eprintln!(
                "RasterRouter[overuse]: {:.0}s wall left, escalation cooling down for commit",
                remaining
            );
        }
        let escalate = prev_overused < esc_gate && !seq_commit_cooldown;
        // Capped: too large an h_scale hides detours from the heuristic and
        // negotiation stalls.
        let h_scale = (1.0 + h_price * (present + mean_pen)).min(h_scale_cap);
        let t_pass = std::time::Instant::now();
        if par_plan {
            use rayon::prelude::*;
            for chunk_nets in to_route.chunks(par_chunk.max(1)) {
                for &net in chunk_nets {
                    if let Some(e) = plans.get(&net) {
                        for &wi in &e.idxs {
                            occ[wi as usize] = occ[wi as usize].saturating_sub(1);
                        }
                    }
                }
                let ctx_ref: &Context = ctx;
                let consecutive_misses_ref = &consecutive_misses;
                let prices = OverusePrices {
                    nt: &nt,
                    occ: &occ,
                    hist: &hist,
                    pin_owner: &pin_owner,
                    present,
                    h_scale,
                };
                let results: Vec<(NetId, PlanOutcome)> = chunk_nets
                    .par_iter()
                    .filter_map(|&net| {
                        let source_wire = resolve_source_wire(ctx_ref, net).ok().flatten()?;
                        let outcome = plan_net_overuse(
                            ctx_ref,
                            net,
                            source_wire,
                            &prices,
                            consecutive_misses_ref,
                            escalate,
                            cfg,
                        );
                        Some((net, outcome))
                    })
                    .collect();
                for (net, outcome) in results {
                    // Interning is sequential and in input order, so node
                    // indices stay deterministic across runs.
                    let idxs = plan_wire_indices(ctx, &mut nt, &mut occ, &mut hist, &outcome.plan);
                    let PlanOutcome {
                        plan,
                        missing: missing_list,
                        deadline_missing,
                    } = outcome;
                    deadline_missing_total += deadline_missing;
                    if plans.get(&net).is_some_and(|e| e.idxs == idxs) {
                        plan_unchanged += 1;
                    }
                    for &wi in &idxs {
                        occ[wi as usize] = occ[wi as usize].saturating_add(1);
                    }
                    record_sink_outcomes(&mut consecutive_misses, net, &plan, &missing_list);
                    let missing = missing_list.len();
                    plans.insert(
                        net,
                        PlanEntry {
                            plan,
                            idxs,
                            missing,
                        },
                    );
                }
            }
        } else {
            let mut last_progress = t_pass;
            for (i, &net) in to_route.iter().enumerate() {
                if let Some(e) = plans.get(&net) {
                    for &wi in &e.idxs {
                        occ[wi as usize] = occ[wi as usize].saturating_sub(1);
                    }
                }
                let source_wire = match resolve_source_wire(ctx, net) {
                    Ok(Some(w)) => w,
                    _ => continue,
                };
                let PlanOutcome {
                    plan,
                    missing: missing_list,
                    deadline_missing,
                } = plan_net_overuse(
                    ctx,
                    net,
                    source_wire,
                    &OverusePrices {
                        nt: &nt,
                        occ: &occ,
                        hist: &hist,
                        pin_owner: &pin_owner,
                        present,
                        h_scale,
                    },
                    &consecutive_misses,
                    escalate,
                    cfg,
                );
                deadline_missing_total += deadline_missing;
                let idxs = plan_wire_indices(ctx, &mut nt, &mut occ, &mut hist, &plan);
                if plans.get(&net).is_some_and(|e| e.idxs == idxs) {
                    plan_unchanged += 1;
                }
                for &wi in &idxs {
                    occ[wi as usize] = occ[wi as usize].saturating_add(1);
                }
                record_sink_outcomes(&mut consecutive_misses, net, &plan, &missing_list);
                let missing = missing_list.len();
                plans.insert(
                    net,
                    PlanEntry {
                        plan,
                        idxs,
                        missing,
                    },
                );
                if cfg.verbose
                    && ((i + 1) % PROGRESS_EVERY_NETS == 0
                        || last_progress.elapsed() >= PROGRESS_INTERVAL)
                {
                    last_progress = std::time::Instant::now();
                    let secs = t_pass.elapsed().as_secs_f64();
                    eprintln!(
                        "  neg pass {} progress: {}/{} nets, {:.1}s, {:.2} nets/s  astar:{}",
                        iter,
                        i + 1,
                        to_route.len(),
                        secs,
                        (i + 1) as f64 / secs,
                        astar_probe::summary(),
                    );
                }
            }
        }

        let mut overused = 0usize;
        let mut max_occ = 0u16;
        let mut paid_penalty_sum = 0f64;
        let mut used_node_count = 0usize;
        let mut occ2 = 0usize;
        let mut occ3 = 0usize;
        let mut occ4p = 0usize;
        let mut tile_over: FxHashMap<i32, u32> = FxHashMap::default();
        for i in 0..nt.len() {
            if hist[i] > 0.0 {
                hist[i] *= hist_decay;
                if hist[i] < HIST_FLOOR {
                    hist[i] = 0.0;
                }
            }
            let o = occ[i];
            if o > 0 {
                // Mean paid penalty scales the next pass's heuristic.
                paid_penalty_sum += (present * o as f32 + hist[i]) as f64;
                used_node_count += 1;
            }
            if o > 1 {
                overused += 1;
                match o {
                    2 => occ2 += 1,
                    3 => occ3 += 1,
                    _ => occ4p += 1,
                }
                *tile_over.entry(nt.tile_of(i)).or_insert(0) += 1;
                hist[i] += (o - 1) as f32 * hist_gain;
                if o > max_occ {
                    max_occ = o;
                }
            }
        }
        // Share of over-use in the worst 1% of tiles: low is smeared, high a wall.
        let mut tile_counts: Vec<u32> = tile_over.values().copied().collect();
        tile_counts.sort_unstable_by(|a, b| b.cmp(a));
        let top1 = (tile_counts.len() / 100).max(1);
        let top_share = if overused > 0 {
            tile_counts[..top1.min(tile_counts.len())]
                .iter()
                .map(|&c| c as usize)
                .sum::<usize>() as f64
                / overused as f64
        } else {
            0.0
        };
        let tiles_touched = tile_counts.len();
        mean_pen = if used_node_count > 0 {
            (paid_penalty_sum / used_node_count as f64) as f32
        } else {
            0.0
        };
        let missing_total: usize = plans.values().map(|e| e.missing).sum();
        eprintln!(
            "RasterRouter[overuse] pass {}: replanned={} overused_wires={} max_occ={} missing_sinks={} escalated={} esc_on={} present={:.2} mean_pen={:.2} occ[2={} 3={} 4+={}] tiles={} top1%={:.1}% {:.1}s (total {:.1}s)",
            iter,
            to_route.len(),
            overused,
            max_occ,
            missing_total,
            consecutive_misses.len(),
            escalate,
            present,
            mean_pen,
            occ2,
            occ3,
            occ4p,
            tiles_touched,
            top_share * 100.0,
            t_pass.elapsed().as_secs_f64(),
            t_all.elapsed().as_secs_f64(),
        );
        let mut mover_on_claimed = 0usize;
        let mut mover_on_shared = 0usize;
        for &n in &to_route {
            let Some(e) = plans.get(&n) else { continue };
            for &i in &e.idxs {
                let i = i as usize;
                // Plans made this pass can name nodes interned after the
                // claim sweep sized the bitset; those are unclaimed.
                if incumbent_claims.contains(i) {
                    mover_on_claimed += 1;
                } else if occ[i] > 1 {
                    mover_on_shared += 1;
                }
            }
        }
        let overlap_prev = to_route.iter().filter(|n| prev_movers.contains(n)).count();
        prev_movers = to_route.iter().copied().collect();
        yield_streak.retain(|n, _| prev_movers.contains(n));
        for &n in &to_route {
            *yield_streak.entry(n).or_insert(0) += 1;
        }
        let mut streak = [0usize; 4];
        for &v in yield_streak.values() {
            let b = match v {
                0..=1 => 0,
                2..=4 => 1,
                5..=14 => 2,
                _ => 3,
            };
            streak[b] += 1;
        }
        let mut occ4_fanout = [0usize; 5];
        for e in plans.values() {
            let b = match ctx.net(e.plan.net).num_users() {
                0..=1 => 0,
                2..=4 => 1,
                5..=16 => 2,
                17..=64 => 3,
                _ => 4,
            };
            for &i in &e.idxs {
                if occ[i as usize] >= HEAVY_OCC {
                    occ4_fanout[b] += 1;
                }
            }
        }
        let pct = |a: usize, b: usize| {
            if b > 0 {
                100.0 * a as f64 / b as f64
            } else {
                0.0
            }
        };
        eprintln!(
            "RasterRouter[overuse] diag pass {}: movers[contested={} missing={} noplan={}] overlap_prev={:.1}% unchanged={:.1}% mover_wires[claimed={} shared={}] streak[1={} 2-4={} 5-14={} 15+={}] occ4_fanout[1={} 2-4={} 5-16={} 17-64={} 65+={}] deadline_miss={}",
            iter,
            mover_contested,
            mover_missing,
            mover_noplan,
            pct(overlap_prev, to_route.len()),
            pct(plan_unchanged, to_route.len()),
            mover_on_claimed,
            mover_on_shared,
            streak[0],
            streak[1],
            streak[2],
            streak[3],
            occ4_fanout[0],
            occ4_fanout[1],
            occ4_fanout[2],
            occ4_fanout[3],
            occ4_fanout[4],
            deadline_missing_total,
        );
        prev_overused = overused;
        last_pass_secs = t_pass.elapsed().as_secs_f64();
        present = (present * growth).min(present_max);

        if overused == 0 && missing_total == 0 {
            eprintln!(
                "RasterRouter[overuse]: negotiation converged at pass {}",
                iter
            );
            break;
        }
    }

    // Unshared plans cannot conflict and commit first; contended ones commit
    // greedily and losers fall through to the finisher.
    let mut commit_order: Vec<NetId> = negotiable_nets.clone();
    commit_order.sort_by_key(|n| {
        let shared = plans.get(n).is_none_or(|e| e.shares_node(&occ));
        (shared, *n)
    });
    let mut committed = 0usize;
    let mut commit_conflicts = 0usize;
    let mut commit_partial = 0usize;
    for &net in &commit_order {
        let Some(e) = plans.get(&net) else { continue };
        if !e.plan.source_wire.is_valid() || e.plan.sink_routes.is_empty() {
            continue;
        }
        match apply_route_plan(ctx, &e.plan) {
            Ok(()) => {
                committed += 1;
                if e.missing > 0 {
                    commit_partial += 1;
                }
            }
            Err(_) => commit_conflicts += 1,
        }
    }
    eprintln!(
        "RasterRouter[overuse]: committed={} ({} partial) conflicts={} {:.1}s total",
        committed,
        commit_partial,
        commit_conflicts,
        t_all.elapsed().as_secs_f64(),
    );

    let finish: Vec<NetId> = nets
        .iter()
        .copied()
        .filter(|&n| needs_routing(ctx, n))
        .collect();
    if finish.is_empty() {
        return validate_all_routed(ctx);
    }
    eprintln!(
        "RasterRouter[overuse]: {} nets to the exclusive finisher",
        finish.len()
    );
    let mut fcfg = cfg.clone();
    fcfg.overuse = false;
    route_nets_exclusive(ctx, &fcfg, &finish)
}
