//! Per-search and per-iteration measurements of nRoute, compiled only with
//! the `router-profile` feature. nRoute reports into one process-wide
//! session, so one routing run at a time may be profiled.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use crate::chipdb::{PipArc, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::netlist::NetId;

use crate::metrics::BoundingBox;

use super::cost_to_go::{Footprint, UNREACHABLE};
use super::two_heap::ForwardResult;
use crate::router::negotiation::NegotiationState;
use crate::router::net::RoutePlan;
use crate::router::search::astar::{
    astar_search, AStarExit, AStarOptions, AStarResult, PathCost, PathCostModel,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct SearchCounters {
    pub pushes: u32,
    pub expanded: u32,
    pub stale_pops: u32,
    pub source_estimate: PathCost,
    pub reached_cost: PathCost,
    pub reached_penalty: PathCost,
    pub group_moves: u32,
    pub reverse_settled: u32,
    pub reverse_promoted: u32,
    pub field_settled: u32,
    pub rerun_cap: PathCost,
    pub reverse_elapsed: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchKind {
    Forward,
    ConstantUphill,
}

#[derive(Clone, Copy, Debug)]
pub struct SearchRecord {
    pub kind: SearchKind,
    pub iteration: u32,
    pub net: NetId,
    pub sink: WireId,
    pub sources: u32,
    pub source_digest: Option<u64>,
    pub path_digest: u64,
    pub path_pips: Option<u32>,
    pub manhattan: Option<u32>,
    pub pops: u32,
    pub counters: SearchCounters,
    pub exit: AStarExit,
    pub reached_wires: Option<u32>,
    pub elapsed: Duration,
    pub reverse: ReverseWork,
    pub nearest_source_cost: Option<PathCost>,
}

#[derive(Clone, Copy, Debug)]
pub struct CostDiff {
    pub iteration: u32,
    pub tracked_wires: u32,
    pub changed: u32,
    pub usage_changed: u32,
    pub history_changed: u32,
    pub present_scale_changed: u32,
    pub reached_previous_iteration: u32,
    pub changed_and_reached: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct IterationSpan {
    pub iteration: u32,
    pub elapsed: Duration,
}

#[derive(Clone, Copy, Debug)]
pub struct ReverseWork {
    pub settled: u32,
    pub known: u32,
    pub elapsed: Duration,
}

impl ReverseWork {
    const NONE: Self = Self {
        settled: 0,
        known: 0,
        elapsed: Duration::ZERO,
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CeilingHeuristic {
    Current,
    Manhattan,
    Exact,
}

impl CeilingHeuristic {
    pub const ALL: [Self; 3] = [Self::Current, Self::Manhattan, Self::Exact];
}

#[derive(Clone, Copy, Debug)]
pub struct CeilingRun {
    pub heuristic: CeilingHeuristic,
    pub pops: u32,
    pub cost: PathCost,
    pub path_digest: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct CeilingSample {
    pub iteration: u32,
    pub net: NetId,
    pub sink: WireId,
    pub sources: u32,
    pub path_pips: u32,
    pub runs: [CeilingRun; 3],
    pub exact_settled: u32,
    pub admissibility_checks: u32,
    pub consistency_checks: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct SinkFootprint {
    pub iteration: u32,
    pub net: NetId,
    pub sink: WireId,
    pub footprint: Footprint,
}

#[derive(Clone, Copy, Debug)]
pub struct NetOverlap {
    pub iteration: u32,
    pub net: NetId,
    pub sinks: usize,
    pub settled_sum: usize,
    pub settled_union: usize,
    pub sink_map_capacity: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct PassMemory {
    pub iteration: u32,
    pub vm_rss_kb: u64,
    pub vm_hwm_kb: u64,
    pub malloc_arena: usize,
    pub malloc_in_use: usize,
    pub malloc_free: usize,
    pub malloc_mmap: usize,
    pub net_map_capacity: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct OverusedConnection {
    pub iteration: u32,
    pub net: NetId,
    pub sink: WireId,
}

#[derive(Clone, Copy, Debug)]
pub struct PassConnections {
    pub iteration: u32,
    pub nets: u32,
    pub connections: u32,
    pub nets_with_overuse: u32,
    pub overused_connections: u32,
    pub planned_pips: u32,
}

#[derive(Default)]
pub struct Profile {
    pub searches: Vec<SearchRecord>,
    pub ceiling: Vec<CeilingSample>,
    pub cost_diffs: Vec<CostDiff>,
    pub spans: Vec<IterationSpan>,
    pub sink_footprints: Vec<SinkFootprint>,
    pub net_overlaps: Vec<NetOverlap>,
    pub pass_memory: Vec<PassMemory>,
    pub overused_connections: Vec<OverusedConnection>,
    pub pass_connections: Vec<PassConnections>,
}

#[derive(Clone, Copy, PartialEq)]
struct WireState {
    usage: u32,
    history: f64,
    hint: f64,
}

struct Snapshot {
    present_cost: f64,
    wires: FxHashMap<WireId, WireState>,
}

#[derive(Default)]
struct Session {
    profile: Profile,
    iteration_start: Option<(u32, Instant)>,
    previous: Option<Snapshot>,
    reached: FxHashSet<WireId>,
}

static STATS: AtomicBool = AtomicBool::new(false);
static FOOTPRINT: AtomicBool = AtomicBool::new(false);
static CEILING_RATE: AtomicU64 = AtomicU64::new(0);
static NEAREST_SOURCE_RERUN: AtomicBool = AtomicBool::new(false);
static ITERATION: AtomicU32 = AtomicU32::new(0);
static SESSION: LazyLock<Mutex<Session>> = LazyLock::new(Mutex::default);

/// Whether forward searches list the wires they reached, for the stats profile.
pub fn retains_reached() -> bool {
    STATS.load(Ordering::Relaxed)
}

/// Clear the session. `stats` retains each search's reached set, which
/// costs time, so a run timed with a sampler passes `false`.
pub fn start(stats: bool) {
    STATS.store(stats, Ordering::SeqCst);
    *SESSION.lock().expect("profile session lock") = Session::default();
}

/// Re-run every forward search with its heuristic capped at the nearest
/// source's, the radius at which a settle stopped before seed pruning.
pub fn rerun_at_nearest_source(enabled: bool) {
    NEAREST_SOURCE_RERUN.store(enabled, Ordering::SeqCst);
}

/// Check one search in `rate` (picked by a hash of net and sink) against the
/// exact cost-to-go, and re-run it under the Manhattan and exact heuristics.
/// 0 disables it.
pub fn sample_ceiling(rate: u64) {
    CEILING_RATE.store(rate, Ordering::SeqCst);
}

/// Record the size of every cost-to-go and the allocator state after each
/// pass. Walking every entry costs time, so a timed run leaves it off.
pub fn record_footprints(enabled: bool) {
    FOOTPRINT.store(enabled, Ordering::SeqCst);
}

fn status_kb(field: &str) -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
    let line = status
        .lines()
        .find(|line| line.starts_with(field))
        .unwrap_or_else(|| panic!("/proc/self/status has {field}"));
    line[field.len()..]
        .trim()
        .trim_end_matches("kB")
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("{field} in /proc/self/status is a kB count"))
}

/// Footprint of every cost-to-go in `costs_to_go` once pass `iteration` ends.
pub(super) fn end_pass_footprint(
    ctx: &Context,
    iteration: usize,
    costs_to_go: &FxHashMap<NetId, super::NetTables>,
) {
    if !FOOTPRINT.load(Ordering::SeqCst) {
        return;
    }
    let iteration = u32::try_from(iteration).expect("iteration fits in u32");
    let malloc = unsafe { libc::mallinfo2() };
    let memory = PassMemory {
        iteration,
        vm_rss_kb: status_kb("VmRSS:"),
        vm_hwm_kb: status_kb("VmHWM:"),
        malloc_arena: malloc.arena,
        malloc_in_use: malloc.uordblks,
        malloc_free: malloc.fordblks,
        malloc_mmap: malloc.hblkhd,
        net_map_capacity: costs_to_go.capacity(),
    };
    let mut nets: Vec<NetId> = costs_to_go.keys().copied().collect();
    nets.sort_unstable();
    let mut sinks = Vec::new();
    let mut overlaps = Vec::new();
    for net in nets {
        let net_costs = &costs_to_go[&net].sinks;
        let mut settled_union = FxHashSet::default();
        let mut overlap = NetOverlap {
            iteration,
            net,
            sinks: net_costs.len(),
            settled_sum: 0,
            settled_union: 0,
            sink_map_capacity: net_costs.capacity(),
        };
        for (&sink, cost_to_go) in net_costs {
            let Some(cost_to_go) = cost_to_go.cost_to_go() else {
                continue;
            };
            let footprint = cost_to_go.footprint(ctx);
            overlap.settled_sum += footprint.settled;
            settled_union.extend(cost_to_go.settled_keys(ctx));
            sinks.push(SinkFootprint {
                iteration,
                net,
                sink,
                footprint,
            });
        }
        overlap.settled_union = settled_union.len();
        overlaps.push(overlap);
    }
    let mut session = SESSION.lock().expect("profile session lock");
    session.profile.pass_memory.push(memory);
    session.profile.sink_footprints.extend(sinks);
    session.profile.net_overlaps.extend(overlaps);
}

pub fn take() -> Profile {
    std::mem::take(&mut SESSION.lock().expect("profile session lock").profile)
}

fn snapshot(state: &NegotiationState) -> Snapshot {
    let keys = state
        .wire_usage
        .keys()
        .chain(state.wire_history.keys())
        .chain(state.external_hints().keys());
    let wires = keys
        .map(|&wire| {
            let wire_state = WireState {
                usage: state.wire_usage.get(&wire).copied().unwrap_or(0),
                history: state.wire_history.get(&wire).copied().unwrap_or(0.0),
                hint: state.external_hints().get(&wire).copied().unwrap_or(0.0),
            };
            (wire, wire_state)
        })
        .collect();
    Snapshot {
        present_cost: state.present_cost,
        wires,
    }
}

fn foreign_cost(state: &NegotiationState, present_cost: f64, wire: WireState) -> f64 {
    state.cfg.base_cost
        + f64::from(wire.usage) * present_cost * state.cfg.present_cost_multiplier
        + wire.history * state.cfg.history_cost_multiplier
        + wire.hint
}

const UNTOUCHED: WireState = WireState {
    usage: 0,
    history: 0.0,
    hint: 0.0,
};

fn diff(
    state: &NegotiationState,
    iteration: u32,
    before: &Snapshot,
    after: &Snapshot,
    reached: &FxHashSet<WireId>,
) -> CostDiff {
    let tracked: FxHashSet<WireId> = before
        .wires
        .keys()
        .chain(after.wires.keys())
        .copied()
        .collect();
    let mut result = CostDiff {
        iteration,
        tracked_wires: tracked.len() as u32,
        changed: 0,
        usage_changed: 0,
        history_changed: 0,
        present_scale_changed: 0,
        reached_previous_iteration: reached.len() as u32,
        changed_and_reached: 0,
    };
    for wire in tracked {
        let old = before.wires.get(&wire).copied().unwrap_or(UNTOUCHED);
        let new = after.wires.get(&wire).copied().unwrap_or(UNTOUCHED);
        let old_cost = foreign_cost(state, before.present_cost, old);
        let new_cost = foreign_cost(state, after.present_cost, new);
        if old_cost == new_cost {
            continue;
        }
        result.changed += 1;
        if reached.contains(&wire) {
            result.changed_and_reached += 1;
        }
        match (
            old.usage != new.usage,
            old.history != new.history || old.hint != new.hint,
        ) {
            (true, _) => result.usage_changed += 1,
            (false, true) => result.history_changed += 1,
            (false, false) => result.present_scale_changed += 1,
        }
    }
    result
}

fn close_span(session: &mut Session, now: Instant) {
    if let Some((iteration, start)) = session.iteration_start.take() {
        session.profile.spans.push(IterationSpan {
            iteration,
            elapsed: now - start,
        });
    }
}

/// Mark the start of negotiation pass `iteration` with the costs its
/// searches will see, and diff those costs against the previous pass.
pub fn begin_iteration(iteration: usize, state: &NegotiationState) {
    let iteration = u32::try_from(iteration).expect("iteration fits in u32");
    let mut session = SESSION.lock().expect("profile session lock");
    close_span(&mut session, Instant::now());
    let current = snapshot(state);
    if let Some(previous) = &session.previous {
        let cost_diff = diff(state, iteration, previous, &current, &session.reached);
        session.profile.cost_diffs.push(cost_diff);
    }
    session.previous = Some(current);
    session.reached.clear();
    ITERATION.store(iteration, Ordering::SeqCst);
    session.iteration_start = Some((iteration, Instant::now()));
}

pub fn end_routing() {
    close_span(
        &mut SESSION.lock().expect("profile session lock"),
        Instant::now(),
    );
}

fn mix(raw: u64) -> u64 {
    let mut z = raw.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

fn set_digest(wires: &FxHashSet<WireId>) -> u64 {
    wires.iter().fold(wires.len() as u64, |acc, wire| {
        acc.wrapping_add(mix(wire.raw()))
    })
}

fn path_digest(path: &[PipId]) -> u64 {
    let mut hasher = FxHasher::default();
    path.hash(&mut hasher);
    hasher.finish()
}

fn min_manhattan(ctx: &Context, sources: &FxHashSet<WireId>, sink: WireId) -> Option<u32> {
    let chipdb = ctx.chipdb();
    let (dx, dy) = chipdb.tile_xy(sink.tile());
    sources
        .iter()
        .map(|source| {
            let (sx, sy) = chipdb.tile_xy(source.tile());
            (sx - dx).unsigned_abs() + (sy - dy).unsigned_abs()
        })
        .min()
}

/// Record one finished nRoute forward search as a [`SearchKind::Forward`]
/// [`SearchRecord`]. `elapsed` covers the whole search, reverse settles
/// included; the record keeps the forward part. `model` holds the heuristic
/// the search ended with, for the reruns.
#[allow(clippy::too_many_arguments)]
pub fn record_forward_search<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    sources: &FxHashSet<WireId>,
    sink: WireId,
    net: NetId,
    result: &ForwardResult,
    elapsed: Duration,
    reverse_known: usize,
) {
    let stats = STATS.load(Ordering::Relaxed);
    let opts = AStarOptions {
        visit_limit: crate::router::search::astar::VisitBudget::Unbounded,
        exhaustive: false,
        retain_trace: stats,
        stop_on_first_touch: false,
    };
    let counters = result.counters;
    let reverse = ReverseWork {
        settled: counters.reverse_settled,
        known: u32::try_from(reverse_known).expect("settled nodes fit in u32"),
        elapsed: counters.reverse_elapsed,
    };
    let elapsed = elapsed.saturating_sub(counters.reverse_elapsed);
    let record = SearchRecord {
        kind: SearchKind::Forward,
        iteration: ITERATION.load(Ordering::Relaxed),
        net,
        sink,
        sources: sources.len() as u32,
        source_digest: stats.then(|| set_digest(sources)),
        path_digest: result.path.as_deref().map_or(0, path_digest),
        path_pips: result.path.as_ref().map(|path| path.len() as u32),
        manhattan: stats.then(|| min_manhattan(ctx, sources, sink)).flatten(),
        pops: result.pops as u32,
        counters,
        exit: result.exit,
        reached_wires: stats.then_some(result.reached.len() as u32),
        elapsed,
        reverse,
        nearest_source_cost: NEAREST_SOURCE_RERUN.load(Ordering::Relaxed).then(|| {
            let model = CappedHeuristic {
                inner: model,
                cap: counters.rerun_cap,
            };
            let rerun = astar_search(ctx, &model, sources, sink, &opts);
            assert_eq!(
                rerun.trace.best_score, result.best_score,
                "net {net:?} sink {sink:?} costs the same under the heuristic capped at the nearest source"
            );
            rerun.trace.best_score
        }),
    };
    let ceiling = match (CEILING_RATE.load(Ordering::Relaxed), &result.path) {
        (rate, Some(path))
            if rate > 0
                && !path.is_empty()
                && mix(u64::from(net.raw()) ^ mix(sink.raw())).is_multiple_of(rate) =>
        {
            Some(ceiling_sample(
                ctx,
                model,
                CeilingSearch {
                    sources,
                    sink,
                    net,
                    path_pips: path.len() as u32,
                    pops: record.pops,
                    cost: result.best_score,
                    path_digest: record.path_digest,
                },
            ))
        }
        _ => None,
    };
    let mut session = SESSION.lock().expect("profile session lock");
    session.profile.searches.push(record);
    session.profile.ceiling.extend(ceiling);
    if stats {
        session.reached.extend(result.reached.iter().copied());
    }
}

/// Run the uphill search of one constant-net sink and record it as a
/// [`SearchKind::ConstantUphill`] [`SearchRecord`].
pub fn profiled_constant_search(
    net: NetId,
    sink: WireId,
    search: impl FnOnce() -> AStarResult,
) -> Option<Vec<PipId>> {
    let start = Instant::now();
    let result = search();
    let elapsed = start.elapsed();
    let record = SearchRecord {
        kind: SearchKind::ConstantUphill,
        iteration: ITERATION.load(Ordering::Relaxed),
        net,
        sink,
        sources: 0,
        source_digest: None,
        path_digest: result.path.as_deref().map_or(0, path_digest),
        path_pips: result.path.as_ref().map(|path| path.len() as u32),
        manhattan: None,
        pops: result.trace.visit_count as u32,
        counters: result.trace.counters,
        exit: result.trace.exit,
        reached_wires: None,
        elapsed,
        reverse: ReverseWork::NONE,
        nearest_source_cost: None,
    };
    SESSION
        .lock()
        .expect("profile session lock")
        .profile
        .searches
        .push(record);
    result.path
}

/// Before pass `iteration` replans, flag every connection whose sink to
/// source path in its net's plan crosses a wire used more than once: the
/// arcs upstream nextpnr router2 would rip up. Runs in stats mode only.
pub fn scan_overused_connections<'a>(
    ctx: &Context,
    iteration: usize,
    state: &NegotiationState,
    plans: impl Iterator<Item = &'a RoutePlan>,
) {
    if !STATS.load(Ordering::SeqCst) {
        return;
    }
    let iteration = u32::try_from(iteration).expect("iteration fits in u32");
    let mut flagged = Vec::new();
    let mut pass = PassConnections {
        iteration,
        nets: 0,
        connections: 0,
        nets_with_overuse: 0,
        overused_connections: 0,
        planned_pips: 0,
    };
    for plan in plans {
        let parents = super::plan_parents(ctx, plan);
        let before = flagged.len();
        for route in &plan.sink_routes {
            if super::walks_overused_wire(ctx, state, &parents, route.sink_wire) {
                flagged.push(OverusedConnection {
                    iteration,
                    net: plan.net,
                    sink: route.sink_wire,
                });
            }
        }
        pass.nets += 1;
        pass.connections += plan.sink_routes.len() as u32;
        pass.nets_with_overuse += u32::from(flagged.len() > before);
        pass.planned_pips += plan
            .sink_routes
            .iter()
            .map(|route| route.pips.len() as u32)
            .sum::<u32>();
    }
    pass.overused_connections = flagged.len() as u32;
    let mut session = SESSION.lock().expect("profile session lock");
    session.profile.overused_connections.extend(flagged);
    session.profile.pass_connections.push(pass);
}

struct CeilingSearch<'a> {
    sources: &'a FxHashSet<WireId>,
    sink: WireId,
    net: NetId,
    path_pips: u32,
    pops: u32,
    cost: PathCost,
    path_digest: u64,
}

fn in_region(ctx: &Context, bboxes: &[BoundingBox], pip: PipId) -> bool {
    let (x, y) = ctx.chipdb().tile_xy(pip.tile());
    bboxes.is_empty() || bboxes.iter().any(|bb| bb.contains(x, y))
}

/// Exact cost to `sink` of every node that reaches it under `model`'s edge
/// costs, walking the forward edges backwards: the region test is on the
/// pip's tile and a blocked node has no incoming edge.
fn backward_distances<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    sink: WireId,
) -> FxHashMap<WireId, PathCost> {
    let graph = ctx.chipdb().routing_graph();
    let mut dist: FxHashMap<WireId, PathCost> = FxHashMap::default();
    let mut heap = BinaryHeap::new();
    dist.insert(sink, 0);
    heap.push(Reverse((0, sink.raw())));
    while let Some(Reverse((d, raw))) = heap.pop() {
        let node = WireId::from_raw(raw);
        if dist[&node] < d || model.is_blocked(ctx, node) {
            continue;
        }
        for arc in graph.uphill_of(node) {
            let pip = arc.pip;
            if !in_region(ctx, model.bboxes(), pip) || !ctx.check_pip_avail(pip) {
                continue;
            }
            let from = graph.wire(arc.node);
            let next = d
                + PathCost::from(model.pip_cost(ctx, &arc))
                + PathCost::from(model.wire_penalty(ctx, node));
            if dist.get(&from).is_none_or(|&known| next < known) {
                dist.insert(from, next);
                heap.push(Reverse((next, from.raw())));
            }
        }
    }
    dist
}

struct TableHeuristic<'a, M> {
    inner: &'a M,
    table: &'a FxHashMap<WireId, PathCost>,
}

impl<M: PathCostModel> PathCostModel for TableHeuristic<'_, M> {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        self.inner.pip_cost(ctx, arc)
    }
    fn wire_penalty(&self, ctx: &Context, wire: WireId) -> DelayT {
        self.inner.wire_penalty(ctx, wire)
    }
    fn heuristic(&self, ctx: &Context, wire: WireId, _dst: WireId) -> PathCost {
        let node = ctx.chipdb().canonical_wire(wire);
        self.table
            .get(&node)
            .copied()
            .unwrap_or(PathCost::from(UNREACHABLE))
    }
    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        self.inner.is_blocked(ctx, wire)
    }
    fn bboxes(&self) -> &[BoundingBox] {
        self.inner.bboxes()
    }
}

struct CappedHeuristic<'a, M> {
    inner: &'a M,
    cap: PathCost,
}

impl<M: PathCostModel> PathCostModel for CappedHeuristic<'_, M> {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        self.inner.pip_cost(ctx, arc)
    }
    fn wire_penalty(&self, ctx: &Context, wire: WireId) -> DelayT {
        self.inner.wire_penalty(ctx, wire)
    }
    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        self.inner.heuristic(ctx, wire, dst).min(self.cap)
    }
    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        self.inner.is_blocked(ctx, wire)
    }
    fn bboxes(&self) -> &[BoundingBox] {
        self.inner.bboxes()
    }
}

struct ManhattanHeuristic<'a, M> {
    inner: &'a M,
}

impl<M: PathCostModel> PathCostModel for ManhattanHeuristic<'_, M> {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        self.inner.pip_cost(ctx, arc)
    }
    fn wire_penalty(&self, ctx: &Context, wire: WireId) -> DelayT {
        self.inner.wire_penalty(ctx, wire)
    }
    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        PathCost::from(ctx.estimate_delay(wire, dst))
    }
    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        self.inner.is_blocked(ctx, wire)
    }
    fn bboxes(&self) -> &[BoundingBox] {
        self.inner.bboxes()
    }
}

fn consistency_checks<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    sink: WireId,
    nodes: impl Iterator<Item = WireId>,
) -> u32 {
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let mut checks = 0u32;
    for node in nodes {
        let bound = model.heuristic(ctx, node, sink);
        for arc in graph.downhill_of(node) {
            let pip = arc.pip;
            if !in_region(ctx, model.bboxes(), pip) {
                continue;
            }
            let next = graph.wire(arc.node);
            if model.is_blocked(ctx, next) {
                continue;
            }
            let edge = PathCost::from(model.pip_cost(ctx, &arc))
                + PathCost::from(model.wire_penalty(ctx, next));
            let next_bound = model.heuristic(ctx, chipdb.pip_dst_tile_wire(pip), sink);
            assert!(
                bound <= edge.saturating_add(next_bound),
                "h is consistent on {node:?} -> {next:?} toward {sink:?}: {bound} > {edge} + {next_bound}"
            );
            checks += 1;
        }
    }
    checks
}

fn ceiling_sample<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    search: CeilingSearch<'_>,
) -> CeilingSample {
    let sink = search.sink;
    let exact = backward_distances(ctx, model, sink);
    let source_distance = search
        .sources
        .iter()
        .filter_map(|source| exact.get(source))
        .min()
        .copied();
    assert_eq!(
        source_distance,
        Some(search.cost),
        "net {:?} sink {sink:?} reached at the exact optimum",
        search.net
    );
    for (&node, &cost_to_go) in &exact {
        let bound = model.heuristic(ctx, node, sink);
        assert!(
            bound <= cost_to_go,
            "h({node:?}) = {bound} is at most the exact cost-to-go {cost_to_go} toward {sink:?}"
        );
    }
    let consistency_checks = consistency_checks(ctx, model, sink, exact.keys().copied());
    let opts = AStarOptions {
        visit_limit: crate::router::search::astar::VisitBudget::Unbounded,
        exhaustive: false,
        retain_trace: false,
        stop_on_first_touch: false,
    };
    let rerun = |heuristic: CeilingHeuristic| {
        let result = match heuristic {
            CeilingHeuristic::Current => {
                return CeilingRun {
                    heuristic,
                    pops: search.pops,
                    cost: search.cost,
                    path_digest: search.path_digest,
                };
            }
            CeilingHeuristic::Manhattan => {
                let model = ManhattanHeuristic { inner: model };
                astar_search(ctx, &model, search.sources, sink, &opts)
            }
            CeilingHeuristic::Exact => {
                let model = TableHeuristic {
                    inner: model,
                    table: &exact,
                };
                astar_search(ctx, &model, search.sources, sink, &opts)
            }
        };
        CeilingRun {
            heuristic,
            pops: result.trace.visit_count as u32,
            cost: result.trace.best_score,
            path_digest: result.path.as_deref().map_or(0, path_digest),
        }
    };
    let runs = CeilingHeuristic::ALL.map(rerun);
    assert_eq!(
        runs[2].cost, search.cost,
        "the exact heuristic keeps the path cost of net {:?} sink {sink:?}",
        search.net
    );
    CeilingSample {
        iteration: ITERATION.load(Ordering::Relaxed),
        net: search.net,
        sink,
        sources: search.sources.len() as u32,
        path_pips: search.path_pips,
        runs,
        exact_settled: exact.len() as u32,
        admissibility_checks: exact.len() as u32,
        consistency_checks,
    }
}
