//! Per-search and per-iteration measurements of Router2, compiled only with
//! the `router-profile` feature. Router2 reports into one process-wide
//! session, so one routing run at a time may be profiled.

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use rustc_hash::{FxHashMap, FxHashSet, FxHasher};

use crate::chipdb::{PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::netlist::NetId;

use super::astar::{astar_search, AStarExit, AStarOptions, PathCostModel};
use super::common::NegotiationState;

#[derive(Clone, Copy, Debug, Default)]
pub struct SearchCounters {
    pub pushes: u32,
    pub expanded: u32,
    pub stale_pops: u32,
    pub source_estimate: DelayT,
    pub reached_cost: DelayT,
    pub reached_penalty: DelayT,
}

#[derive(Clone, Copy, Debug)]
pub struct SearchRecord {
    pub iteration: u32,
    pub net: NetId,
    pub sink: WireId,
    pub sources: u32,
    pub source_digest: u64,
    pub path_digest: u64,
    pub path_pips: Option<u32>,
    pub manhattan: Option<u32>,
    pub pops: u32,
    pub counters: SearchCounters,
    pub exit: AStarExit,
    pub reached_wires: Option<u32>,
    pub elapsed: Duration,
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

#[derive(Default)]
pub struct Profile {
    pub searches: Vec<SearchRecord>,
    pub cost_diffs: Vec<CostDiff>,
    pub spans: Vec<IterationSpan>,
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
static ITERATION: AtomicU32 = AtomicU32::new(0);
static SESSION: LazyLock<Mutex<Session>> = LazyLock::new(Mutex::default);

/// Clear the session. `stats` retains each search's reached set, which
/// costs time, so a run timed with a sampler passes `false`.
pub fn start(stats: bool) {
    STATS.store(stats, Ordering::SeqCst);
    *SESSION.lock().expect("profile session lock") = Session::default();
}

pub fn take() -> Profile {
    std::mem::take(&mut SESSION.lock().expect("profile session lock").profile)
}

fn snapshot(state: &NegotiationState) -> Snapshot {
    let keys = state
        .wire_usage
        .keys()
        .chain(state.wire_history.keys())
        .chain(state.external_hints.keys());
    let wires = keys
        .map(|&wire| {
            let wire_state = WireState {
                usage: state.wire_usage.get(&wire).copied().unwrap_or(0),
                history: state.wire_history.get(&wire).copied().unwrap_or(0.0),
                hint: state.external_hints.get(&wire).copied().unwrap_or(0.0),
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

/// [`astar_search`] for Router2, recording one [`SearchRecord`].
pub fn profiled_search<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    sources: &FxHashSet<WireId>,
    sink: WireId,
    net: NetId,
    opts: AStarOptions,
) -> Option<Vec<PipId>> {
    let stats = STATS.load(Ordering::Relaxed);
    let opts = AStarOptions {
        retain_trace: stats,
        ..opts
    };
    let start = Instant::now();
    let result = astar_search(ctx, model, sources, sink, &opts);
    let elapsed = start.elapsed();
    let trace = &result.trace;
    let record = SearchRecord {
        iteration: ITERATION.load(Ordering::Relaxed),
        net,
        sink,
        sources: sources.len() as u32,
        source_digest: set_digest(sources),
        path_digest: result.path.as_deref().map_or(0, path_digest),
        path_pips: result.path.as_ref().map(|path| path.len() as u32),
        manhattan: min_manhattan(ctx, sources, sink),
        pops: trace.visit_count as u32,
        counters: trace.counters,
        exit: trace.exit,
        reached_wires: stats.then_some(trace.visited.len() as u32),
        elapsed,
    };
    let mut session = SESSION.lock().expect("profile session lock");
    session.profile.searches.push(record);
    if stats {
        session.reached.extend(trace.visited.keys().copied());
    }
    drop(session);
    result.path
}
