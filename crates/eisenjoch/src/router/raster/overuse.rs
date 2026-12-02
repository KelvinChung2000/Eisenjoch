//! The raster router's over-use mode (`RasterRouterCfg::overuse`): nets share
//! routing nodes under PathFinder prices that grow until sharing stops paying,
//! and the exclusive pass finishes whatever negotiation leaves.

use crate::chipdb::{PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use rustc_hash::{FxHashMap, FxHashSet};

use super::ripup::{EXPLORE_BBOX_MARGIN_MIN, EXPLORE_BBOX_SPAN_MULT};
use super::segment::{astar_probe, H_WEIGHT};
use super::{route_nets_exclusive, RasterRouterCfg};
use crate::router::net::net_fully_routed;
use crate::router::net::{
    apply_route_plan, collect_sink_wires, is_global_net, resolve_source_wire,
    source_wire_const_value, RoutePlan, SinkRoute,
};
use crate::router::search::astar::{astar_search, AStarOptions, PathCostModel, VisitBudget};
use crate::router::validate::validate_all_routed;
use crate::router::RouterError;

// ---------------------------------------------------------------------------
// Over-use negotiation (PathFinder)
// ---------------------------------------------------------------------------

/// Fixed-point scale for every term of the over-use cost model. `DelayT` is
/// an integer and `wire_penalty` used to cast an unscaled `present × occ +
/// history` straight to it, so every price below 1.0 truncated to zero: at
/// present 0.5-0.86 plain pair sharing was free for the first four passes,
/// and history accrued in 0.25 steps the cast discarded. Pip cost, wire
/// penalty and heuristic all carry this factor, so the ratios between them
/// are unchanged and only the resolution improves.
const OVERUSE_COST_SCALE: DelayT = 16;

/// Compact indices for the routing nodes negotiation has seen, so occupancy
/// and history live in flat vectors that grow with the nodes plans actually
/// use. A table over every tile wire on the chip costs memory in proportion
/// to the device whatever the design, and every multi-tile node in it was
/// counted once per tile it crosses.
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

    /// Index of a node some plan has used, or `None` if none has: it then
    /// has no occupancy and no history.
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

/// Node indices a plan occupies: source, every pip destination and every
/// sink, deduplicated, so one net contributes exactly one unit of demand per
/// routing node it crosses. Interns new nodes and grows `occ` and `hist` to
/// cover them.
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

/// exclusive model's `DelayT::MAX/4` wall. BEL-pin reservations stay walls —
/// a foreign net planning through a sink pin's node can never be priced out
/// of the way, only displaced, which negotiation cannot express.
struct OveruseCostModel<'a> {
    net: NetId,
    bbox: Option<&'a BoundingBox>,
    prices: &'a OverusePrices<'a>,
}

struct OverusePrices<'a> {
    nt: &'a NodeTable,
    occ: &'a [u16],
    hist: &'a [f32],
    reserved: &'a FxHashMap<WireId, NetId>,
    present: f32,
    /// Price-aware heuristic multiplier, ≥ 1.0. Prices inflate g while a
    /// manhattan h estimates base cost only, so pruning decays as present
    /// grows — pass walls went 92s → 1950s on that mechanism alone. The
    /// caller scales this with the price level to keep search width flat.
    h_scale: f32,
}

impl<'a> PathCostModel for OveruseCostModel<'a> {
    fn pip_cost(&self, _ctx: &Context, _pip: PipId) -> DelayT {
        OVERUSE_COST_SCALE
    }

    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        let prices = self.prices;
        if let Some(&owner) = prices.reserved.get(&wire) {
            if owner != self.net {
                return DelayT::MAX / 4;
            }
        }
        let Some(i) = prices.nt.get(wire) else {
            return 0;
        };
        let price = prices.present * prices.occ[i] as f32 + prices.hist[i];
        (price * OVERUSE_COST_SCALE as f32).round() as DelayT
    }

    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> DelayT {
        let chipdb = ctx.chipdb();
        let (wx, wy) = chipdb.tile_xy(wire.tile());
        let (dx, dy) = chipdb.tile_xy(dst.tile());
        let m = ((wx - dx).abs() + (wy - dy).abs()) as f32;
        (m * H_WEIGHT as f32 * self.prices.h_scale * OVERUSE_COST_SCALE as f32) as DelayT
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

/// One net's planning result. `deadline_missing` counts the sinks skipped by
/// the wall-clock `net_deadline` rather than exhausted by the A*: that branch
/// makes a pass's outcome depend on machine load, so it has to be observable
/// before any A/B on this loop can be called deterministic.
struct PlanOutcome {
    plan: RoutePlan,
    missing: Vec<WireId>,
    deadline_missing: usize,
}

/// Plan one net under congestion pricing. Same tree-growth shape as
/// `route_net_raster`; returns the plan and the sinks that stayed missing
/// (visit cap or per-net deadline), which keep the net dirty next pass.
///
/// A sink in `missed` failed on an earlier pass: prices push its cheapest
/// path past what the manhattan heuristic predicts, so the default cap and
/// margin misreport it as unroutable. It retries with the cap doubled per
/// consecutive miss (≤8×) inside the cleanup-proven `max(60, 3·span)` bbox,
/// while every other sink keeps the cheap limits.
fn plan_net_overuse(
    ctx: &Context,
    net: NetId,
    source_wire: WireId,
    prices: &OverusePrices,
    missed: &FxHashMap<(NetId, WireId), u8>,
    escalate: bool,
    cfg: &RasterRouterCfg,
) -> PlanOutcome {
    let chipdb = ctx.chipdb();
    let sink_wires = collect_sink_wires(ctx, net);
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
    // Built lazily: most nets have no escalated sink, and the wide bbox is
    // only correct to reuse because it depends on the net, not the sink.
    let mut wide_bbox: Option<BoundingBox> = None;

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
    let net_deadline =
        std::time::Instant::now() + std::time::Duration::from_millis(2000 + n_sinks as u64 * 10);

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
            missed.get(&(net, sink_wire)).copied().unwrap_or(0)
        } else {
            0
        };
        let (sink_bbox, sink_limit) = if level > 0 {
            if wide_bbox.is_none() {
                let bel_bbox = crate::metrics::compute_bbox(ctx, net, 0);
                let span = (bel_bbox.x1 - bel_bbox.x0)
                    .max(bel_bbox.y1 - bel_bbox.y0)
                    .max(0);
                let margin = EXPLORE_BBOX_MARGIN_MIN.max(span * EXPLORE_BBOX_SPAN_MULT);
                wide_bbox = Some(crate::metrics::compute_bbox(ctx, net, margin));
            }
            (
                wide_bbox.as_ref(),
                cfg.sink_visit_limit.map(|v| v << level.min(3)),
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

/// PathFinder pass loop. Plans live in router-owned state, wires may be
/// shared, and each pass replans exactly the nets touching shared wires
/// under prices that grow until sharing stops paying. Convergence commits
/// every plan through the atomic `apply_route_plan`; const nets, clock nets
/// and anything negotiation could not finish then go through the exclusive
/// path, whose cleanup stage owns their special-case routing.
pub(super) fn route_nets_overuse(
    ctx: &mut Context,
    cfg: &RasterRouterCfg,
    nets: &[NetId],
) -> Result<(), RouterError> {
    let env_f32 = |name: &str, default: f32| crate::env::var::<f32>(name).unwrap_or(default);
    let present0 = env_f32("EISENJOCH_ROUTE_PRESENT", 0.5);
    let growth = env_f32("EISENJOCH_ROUTE_PRESENT_GROWTH", 1.4);
    let hist_gain = env_f32("EISENJOCH_ROUTE_HIST_GAIN", 1.0);
    // Escalated retries only pay once contention is low enough for them to
    // succeed: ungated, 40k escalated sinks retried expensively every
    // mid-game pass and mostly failed (commit 7d4ee4b), 2.5x the wall for
    // 20% of the missing.
    let esc_gate = env_f32("EISENJOCH_ROUTE_ESC_GATE", 1_500_000.0) as usize;
    // Heuristic scale per unit of present price. Prices inflate g while the
    // manhattan h estimates base cost only, so search width grows with the
    // price level; scaling h back restores the pruning at the cost of extra
    // inadmissibility on top of H_WEIGHT's.
    let h_price = env_f32("EISENJOCH_ROUTE_H_PRICE", 0.5);
    // Wall budget for the negotiation loop. On expiry the loop exits and
    // commits best-effort, so every run yields an end-to-end unrouted count
    // comparable with the exclusive baseline instead of dying mid-pass.
    let neg_wall = std::time::Duration::from_secs_f32(env_f32("EISENJOCH_ROUTE_NEG_WALL", 1800.0));
    // Parallel planning against occupancy frozen at pass start. Plans never
    // bind ctx in this mode, so the historical objection (60% bind-conflict
    // rejections) is structurally void; the cost is in-pass staleness —
    // nets stop seeing each other's same-pass choices — which negotiation
    // absorbs as slightly higher over-use per pass.
    let par_plan = crate::env::flag("EISENJOCH_ROUTE_PAR");
    // Present is a within-pass separator, not the long-run one: uncapped it
    // compounded to 78 by pass 15 and froze the system (every wire
    // astronomical, relative differences gone, over-use RISING). History
    // carries the durable separation, so present saturates here.
    let present_max = env_f32("EISENJOCH_ROUTE_PRESENT_MAX", 8.0);
    // Fraction of dirty nets replanned per pass. Frozen-cost planning makes
    // colliding nets move in lockstep — both sides of a shared wire detour
    // identically and re-collide; replanning only a (net, pass)-hashed
    // subset breaks the duel asymmetrically.
    let par_frac = env_f32("EISENJOCH_ROUTE_PAR_FRAC", 0.5);
    // Without decay, chronic wires accumulate history without bound: real
    // path costs outrun any fixed heuristic scale (pass cost compounded 25s
    // -> 115s by pass 40) and stale congestion stays repellent after the
    // contention has moved. Decayed each pass before the new excess lands.
    let hist_decay = env_f32("EISENJOCH_ROUTE_HIST_DECAY", 0.9);
    let h_max = env_f32("EISENJOCH_ROUTE_H_MAX", 6.0);
    // Chunk size for parallel planning. Whole-pass frozen costs drain
    // over-use at ~0.3%/pass because colliding nets never see each other
    // move; the sequential regime's 20-50%/pass drain is intra-pass
    // visibility. Chunks bound the staleness to chunk_size nets: usage
    // applies between chunks, so later chunks price earlier chunks' moves.
    let par_chunk = env_f32("EISENJOCH_ROUTE_PAR_CHUNK", 4096.0) as usize;
    // Asymmetric conflict resolution. Both owners of a contested node used to
    // replan every pass, so both fled and both re-collided elsewhere: over-use
    // oscillated without progress, and 67% of it was plain pairs (occ=2)
    // smeared over 83% of the tiles. Here nets claim their wires in a fixed
    // order and only the net that finds a wire already claimed yields, so each
    // contested node keeps an incumbent and sheds exactly one occupant.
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
    let mut reserved: FxHashMap<WireId, NetId> = FxHashMap::default();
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
            match reserved.entry(w) {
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
        reserved.len(),
        reservation_conflicts,
    );

    // Const and global nets never route through the priced A* — the const
    // fast path and the whole-chip global search live in the exclusive
    // cleanup — so they go straight to the finisher.
    let mut ordinary: Vec<NetId> = Vec::new();
    for &net in nets {
        if let Ok(Some(w)) = resolve_source_wire(ctx, net) {
            if source_wire_const_value(ctx, w) == 0 && !is_global_net(ctx, net) {
                ordinary.push(net);
            }
        }
    }
    // High fanout first, then net id: identical ordering intent to the
    // exclusive pass, and fully deterministic.
    ordinary.sort_by_key(|&n| (usize::MAX - ctx.net(n).num_users(), n));

    struct PlanEntry {
        plan: RoutePlan,
        idxs: Vec<u32>,
        missing: usize,
    }
    let mut plans: FxHashMap<NetId, PlanEntry> = FxHashMap::default();
    // (net, sink) -> consecutive misses; drives the escalated retry and is
    // cleared the pass the sink routes.
    let mut missed: FxHashMap<(NetId, WireId), u8> = FxHashMap::default();
    let mut prev_overused = usize::MAX;
    let mut last_pass_secs = 0f64;
    let mut mean_pen = 0f32;
    let mut present = present0;
    let t_all = std::time::Instant::now();
    // Fixed-point diagnostics. The pass line reports the residual's size and
    // shape; these report who produces it — whether the same nets yield every
    // pass, what they collide with, and whether replanning moves them at all.
    let mut prev_movers: FxHashSet<NetId> = FxHashSet::default();
    let mut yield_streak: FxHashMap<NetId, u32> = FxHashMap::default();

    for iter in 0..cfg.max_iterations {
        // Claims survive the pass so the diagnostic can separate mover-vs-
        // incumbent collisions from mover-vs-mover ones; empty outside
        // single-mover mode, where no net holds a claim.
        let mut claimed: Vec<u64> = Vec::new();
        let mut mover_contested = 0usize;
        let mut mover_missing = 0usize;
        let mut mover_noplan = 0usize;
        let mut plan_unchanged = 0usize;
        let mut deadline_missing_total = 0usize;
        let dirty: Vec<NetId> = if iter == 0 {
            ordinary.clone()
        } else if single_mover {
            // One sequential claim sweep in net order; a bitset over the
            // flat wire space keeps it O(total plan wires).
            claimed = vec![0u64; nt.len().div_ceil(64)];
            let mut movers: Vec<NetId> = Vec::new();
            for &n in &ordinary {
                let Some(e) = plans.get(&n) else {
                    mover_noplan += 1;
                    movers.push(n);
                    continue;
                };
                let contested = e.idxs.iter().any(|&i| {
                    let i = i as usize;
                    claimed[i >> 6] & (1u64 << (i & 63)) != 0
                });
                if contested {
                    mover_contested += 1;
                    movers.push(n);
                } else if e.missing > 0 {
                    mover_missing += 1;
                    movers.push(n);
                } else {
                    for &i in &e.idxs {
                        let i = i as usize;
                        claimed[i >> 6] |= 1u64 << (i & 63);
                    }
                }
            }
            movers
        } else {
            ordinary
                .iter()
                .copied()
                .filter(|n| match plans.get(n) {
                    Some(e) => e.missing > 0 || e.idxs.iter().any(|&i| occ[i as usize] > 1),
                    None => true,
                })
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
                    (h.finish() % 1000) < (par_frac * 1000.0) as u64
                })
                .collect()
        } else {
            dirty
        };
        if to_route.is_empty() {
            // The hash left this pass's subset empty; spin the pass cheaply.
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
        // Escalation reinflates over-use by design (readmitted demand), so
        // committing straight after an escalated pass maximises conflicts
        // (33430 on the 8881045 run). With under ~2.5 pass-times of wall
        // left, escalation yields to cheap deflation passes so commit lands
        // on a settled state.
        let remaining = neg_wall.as_secs_f64() - t_all.elapsed().as_secs_f64();
        // Sequential-only: in the parallel regime the 2.5x window flip-flops
        // as escalated and cheap passes alternate, bouncing recoveries in and
        // out, and the finisher absorbs commit conflicts anyway.
        let cooldown = !par_plan && last_pass_secs > 0.0 && remaining < 2.5 * last_pass_secs;
        if cooldown && prev_overused < esc_gate {
            eprintln!(
                "RasterRouter[overuse]: {:.0}s wall left, escalation cooling down for commit",
                remaining
            );
        }
        let escalate = prev_overused < esc_gate && !cooldown;
        // The ceiling is the negotiation-blindness bound: at h_scale ~14 the
        // par4 run froze — searches beeline, detours are invisible to the
        // heuristic, and over-use sat at 2.78M for fifteen flat passes with
        // every price signal screaming. Width costs pops; blindness costs
        // convergence.
        let h_scale = (1.0 + h_price * (present + mean_pen)).min(h_max);
        let t_pass = std::time::Instant::now();
        if par_plan {
            // Chunked parallel pass: within a chunk workers price against
            // frozen state, between chunks usage applies, so a chunk is the
            // staleness bound. Application stays in input order per chunk,
            // keeping the pass deterministic.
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
                let missed_ref = &missed;
                let prices = OverusePrices {
                    nt: &nt,
                    occ: &occ,
                    hist: &hist,
                    reserved: &reserved,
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
                            missed_ref,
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
                    for sr in &plan.sink_routes {
                        if let std::collections::hash_map::Entry::Occupied(mut e) =
                            missed.entry((net, sr.sink_wire))
                        {
                            let l = *e.get();
                            if l <= 1 {
                                e.remove();
                            } else {
                                e.insert(l - 1);
                            }
                        }
                    }
                    for &s in &missing_list {
                        let e = missed.entry((net, s)).or_insert(0);
                        *e = (*e + 1).min(8);
                    }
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
                        reserved: &reserved,
                        present,
                        h_scale,
                    },
                    &missed,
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
                // Decay, not clear: a sink that recovered at an escalated budget
                // reverts to the cheap cap next replan if its entry vanishes, and
                // re-strands under the now-higher prices — the pass-4→5 sawtooth
                // (26415→45325 missing) was exactly the recovered population.
                for sr in &plan.sink_routes {
                    if let std::collections::hash_map::Entry::Occupied(mut e) =
                        missed.entry((net, sr.sink_wire))
                    {
                        let l = *e.get();
                        if l <= 1 {
                            e.remove();
                        } else {
                            e.insert(l - 1);
                        }
                    }
                }
                for &s in &missing_list {
                    let e = missed.entry((net, s)).or_insert(0);
                    *e = (*e + 1).min(8);
                }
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
                    && ((i + 1) % 5000 == 0
                        || last_progress.elapsed() >= std::time::Duration::from_secs(60))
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
        let mut pen_sum = 0f64;
        let mut pen_cnt = 0usize;
        // Structure of the residual, not just its size: occ=2 smeared over
        // the chip is a pricing failure, occ>=4 concentrated in a few tiles
        // is a capacity wall, and the two want opposite fixes.
        let mut occ2 = 0usize;
        let mut occ3 = 0usize;
        let mut occ4p = 0usize;
        let mut tile_over: FxHashMap<i32, u32> = FxHashMap::default();
        for i in 0..nt.len() {
            if hist[i] > 0.0 {
                hist[i] *= hist_decay;
                if hist[i] < 0.01 {
                    hist[i] = 0.0;
                }
            }
            let o = occ[i];
            if o > 0 {
                // The mean penalty a route actually pays per used wire; the
                // next pass's heuristic scales by it, so search width tracks
                // the real price level (present AND history) instead of a
                // stale proxy frozen at the present cap.
                pen_sum += (present * o as f32 + hist[i]) as f64;
                pen_cnt += 1;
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
        // Concentration: what share of the over-use sits in the worst 1% of
        // tiles that carry any. Near 1% means smeared, near 50% means a wall.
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
        mean_pen = if pen_cnt > 0 {
            (pen_sum / pen_cnt as f64) as f32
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
            missed.len(),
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
        // A mover blocked by a claimed wire is blocked by an incumbent that
        // will not move this pass; a mover on an unclaimed shared wire is
        // blocked by another mover. The two want opposite fixes, so they are
        // counted apart.
        let mut mover_on_claimed = 0usize;
        let mut mover_on_shared = 0usize;
        for &n in &to_route {
            let Some(e) = plans.get(&n) else { continue };
            for &i in &e.idxs {
                let i = i as usize;
                // Plans made this pass can name nodes interned after the
                // claim sweep sized the bitset; those are unclaimed.
                if claimed
                    .get(i >> 6)
                    .is_some_and(|word| word & (1u64 << (i & 63)) != 0)
                {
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
        // Fanout of the nets sitting on the occ>=4 nodes that now dominate the
        // residual: if a few high-fanout trees own them, fanout-first
        // incumbency is the wrong claim order for exactly those nodes.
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
                if occ[i as usize] >= 4 {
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

    // Commit. Plans are consistent when negotiation converged. When the wall
    // budget cut it short, nets whose plans touch no shared wire cannot
    // conflict with each other and commit first; the still-contended rest
    // commit greedily and the losers fall through to the finisher unbound.
    let mut commit_order: Vec<NetId> = ordinary.clone();
    commit_order.sort_by_key(|n| {
        let dirty = plans
            .get(n)
            .map(|e| e.idxs.iter().any(|&i| occ[i as usize] > 1))
            .unwrap_or(true);
        (dirty, *n)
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

    // Finisher: const, clock and every net negotiation left unfinished, on
    // the exclusive path whose cleanup owns their routing.
    let finish: Vec<NetId> = nets
        .iter()
        .copied()
        .filter(|&n| {
            let net = ctx.net(n);
            net.is_alive() && net.has_driver() && net.num_users() > 0 && !net_fully_routed(ctx, n)
        })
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
