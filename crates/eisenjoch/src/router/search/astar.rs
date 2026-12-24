//! The shared A* / Dijkstra kernel over the routing graph; callers supply a
//! [`PathCostModel`].
//!
//! Vertices are routing nodes keyed by their canonical wire
//! ([`ChipDb::canonical_wire`](crate::chipdb::ChipDb::canonical_wire)), so a
//! chip-spanning node is one pop. Each queue entry also carries the tile wire the
//! search entered through, which the region and heuristic use because a long node's
//! root can be far from where the search is.
//!
//! Each node is expanded once, so the first-pop result is optimal only for a
//! consistent heuristic (`h(u) ≤ cost(u, v) + h(v)`, `h(dst) = 0`); admissibility
//! alone is not enough.

use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::{hash_map::Entry, BinaryHeap};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::{ChipDb, NodeId, PipArc, PipId, RoutingGraph, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;

use super::visits::{Visit, Visits};

/// A sum of [`PathCostModel`] edge costs. An edge is a pip cost plus a wire
/// penalty, two `DelayT`s, so a simple path below 2^31 nodes sums below
/// `PathCost::MAX`.
pub type PathCost = i64;

/// Cost and heuristic for [`astar_search`]; an inconsistent heuristic may yield a
/// suboptimal path.
pub trait PathCostModel {
    /// Must be non-negative.
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT;

    /// Extra cost paid on arriving at `wire`, e.g. congestion.
    #[inline]
    fn wire_penalty(&self, _ctx: &Context, _wire: WireId) -> DelayT {
        0
    }

    /// Lower bound on the remaining cost to `dst`; `0` makes the search Dijkstra.
    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost;

    /// Excludes `wire` from expansion. Blocking foreign-bound wires outright, rather
    /// than pricing them high, drains the heap fast when no free path exists.
    #[inline]
    fn is_blocked(&self, _ctx: &Context, _wire: WireId) -> bool {
        false
    }

    /// Excludes `pip`. By default a search takes the pips that the context makes available.
    #[inline]
    fn is_pip_blocked(&self, ctx: &Context, pip: PipId) -> bool {
        !ctx.check_pip_avail(pip)
    }

    /// Cost already paid on reaching the source `wire`. Only nRoute's
    /// forward search reads it.
    #[inline]
    fn source_cost(&self, _wire: WireId) -> PathCost {
        0
    }

    /// The search region as a union of boxes; empty means unbounded.
    #[inline]
    fn bboxes(&self) -> &[BoundingBox] {
        &[]
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AStarOptions {
    pub visit_limit: VisitBudget,
    /// Ignore `dst` and run until the heap drains or the visit limit fires.
    pub exhaustive: bool,
    /// Keep the full visited map in the returned trace.
    pub retain_trace: bool,
    /// Stop when `dst_wire` is first reached rather than popped, trading optimality
    /// for speed. Ignored when `exhaustive` is set.
    pub stop_on_first_touch: bool,
}

impl Default for AStarOptions {
    fn default() -> Self {
        Self {
            visit_limit: VisitBudget::Scaled,
            exhaustive: false,
            retain_trace: true,
            stop_on_first_touch: false,
        }
    }
}

/// The most heap pops a search may make before it exits with
/// [`AStarExit::VisitLimit`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VisitBudget {
    Scaled,
    Limit(usize),
    Unbounded,
}

impl VisitBudget {
    pub fn limit_or_scaled(limit: Option<usize>) -> Self {
        limit.map_or(Self::Scaled, Self::Limit)
    }

    fn max_visits(self, scaled: impl FnOnce() -> usize) -> usize {
        match self {
            Self::Scaled => scaled(),
            Self::Limit(limit) => limit,
            Self::Unbounded => usize::MAX,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AStarExit {
    Reached,
    HeapDrained,
    VisitLimit,
}

pub struct AStarTrace {
    /// Heap pops, including stale entries.
    pub visit_count: usize,
    pub max_visits: usize,
    /// `PathCost::MAX` if `dst` was never reached.
    pub best_score: PathCost,
    pub exit: AStarExit,
    /// Closest manhattan distance to `dst` of any popped wire (`usize::MAX` if none):
    /// separates a search walled at the pin from one starved en route.
    pub min_approach: usize,
    /// `wire -> (cost, penalty, parent_pip, came_from_wire)`; `parent_pip` is `None`
    /// for a free node hop.
    pub visited: FxHashMap<WireId, TraceVisit>,
    #[cfg(feature = "router-profile")]
    pub counters: crate::router::nroute::profile::SearchCounters,
}

pub struct AStarResult {
    /// Empty if `dst` was a source wire, `None` if it was never reached.
    pub path: Option<Vec<PipId>>,
    pub trace: AStarTrace,
}

#[inline]
fn bbox_area(bb: &BoundingBox) -> usize {
    let width = (bb.x1 - bb.x0 + 1).max(0) as usize;
    let height = (bb.y1 - bb.y0 + 1).max(0) as usize;
    width.saturating_mul(height)
}

const DISTANCE_SLACK_TILES: usize = 8;
const VISITS_PER_DISTANCE_SQ: usize = 128;
const MIN_VISITS: usize = 10_000;
const VISITS_PER_REGION_TILE: usize = 256;
const VISITS_PER_GRID_TILE: usize = 10;
const MIN_GRID_VISITS: usize = 100_000;

#[inline]
fn default_visit_limit_for_search(
    grid_area: usize,
    min_manhattan: usize,
    region_tiles: Option<usize>,
) -> usize {
    let distance_budget = min_manhattan
        .saturating_add(DISTANCE_SLACK_TILES)
        .saturating_pow(2)
        .saturating_mul(VISITS_PER_DISTANCE_SQ)
        .max(MIN_VISITS);
    let region_budget = region_tiles
        .unwrap_or(grid_area)
        .saturating_mul(VISITS_PER_REGION_TILE)
        .max(MIN_VISITS);
    distance_budget.min(region_budget).min(
        grid_area
            .saturating_mul(VISITS_PER_GRID_TILE)
            .max(MIN_GRID_VISITS),
    )
}

enum SearchRegion<'a> {
    Unbounded,
    Single(&'a BoundingBox),
    Mask(RegionMask),
}

/// Tiles covered by a union of boxes, stored over the union's bounding rectangle.
struct RegionMask {
    x0: i32,
    y0: i32,
    width: usize,
    height: usize,
    bits: Vec<bool>,
}

impl RegionMask {
    /// The union clipped to a `w` x `h` grid, and how many tiles it covers.
    fn from_boxes(boxes: &[BoundingBox], w: i32, h: i32) -> (Self, usize) {
        let x0 = boxes.iter().map(|b| b.x0).min().unwrap_or(0).max(0);
        let y0 = boxes.iter().map(|b| b.y0).min().unwrap_or(0).max(0);
        let x1 = boxes.iter().map(|b| b.x1).max().unwrap_or(-1).min(w - 1);
        let y1 = boxes.iter().map(|b| b.y1).max().unwrap_or(-1).min(h - 1);
        let width = (x1 - x0 + 1).max(0) as usize;
        let height = (y1 - y0 + 1).max(0) as usize;
        let mut bits = vec![false; width * height];
        let mut covered = 0usize;
        for bb in boxes {
            for y in bb.y0.max(y0)..=bb.y1.min(y1) {
                for x in bb.x0.max(x0)..=bb.x1.min(x1) {
                    let idx = (y - y0) as usize * width + (x - x0) as usize;
                    if !bits[idx] {
                        bits[idx] = true;
                        covered += 1;
                    }
                }
            }
        }
        let mask = Self {
            x0,
            y0,
            width,
            height,
            bits,
        };
        (mask, covered)
    }

    #[inline]
    fn contains(&self, x: i32, y: i32) -> bool {
        let (dx, dy) = (x - self.x0, y - self.y0);
        dx >= 0
            && dy >= 0
            && (dx as usize) < self.width
            && (dy as usize) < self.height
            && self.bits[dy as usize * self.width + dx as usize]
    }
}

impl<'a> SearchRegion<'a> {
    #[inline]
    fn contains(&self, (x, y): (i32, i32)) -> bool {
        match self {
            Self::Unbounded => true,
            Self::Single(bb) => bb.contains(x, y),
            Self::Mask(mask) => mask.contains(x, y),
        }
    }
}

fn build_search_region<'a>(
    chipdb: &ChipDb,
    bboxes: &'a [BoundingBox],
) -> (SearchRegion<'a>, Option<usize>) {
    match bboxes {
        [] => (SearchRegion::Unbounded, None),
        [bb] => (SearchRegion::Single(bb), Some(bbox_area(bb))),
        many => {
            let (mask, covered_tiles) =
                RegionMask::from_boxes(many, chipdb.width(), chipdb.height());
            (SearchRegion::Mask(mask), Some(covered_tiles))
        }
    }
}

pub type TraceVisit = (PathCost, PathCost, Option<PipId>, WireId);

thread_local! {
    static VISITS: RefCell<Visits<()>> = RefCell::default();
}

enum VisitState<'a> {
    Trace {
        visited: FxHashMap<WireId, TraceVisit>,
        expanded: FxHashSet<WireId>,
    },
    Fast(&'a mut Visits<()>),
}

struct Visited<'a> {
    chipdb: &'a ChipDb,
    graph: &'a RoutingGraph,
    state: VisitState<'a>,
}

impl<'a> Visited<'a> {
    fn new(chipdb: &'a ChipDb, state: VisitState<'a>) -> Self {
        Self {
            chipdb,
            graph: chipdb.routing_graph(),
            state,
        }
    }

    #[inline]
    fn score(&self, node: NodeId) -> Option<PathCost> {
        match &self.state {
            VisitState::Trace { visited, .. } => visited
                .get(&self.graph.wire(node))
                .map(|&(cost, penalty, _, _)| cost + penalty),
            VisitState::Fast(visits) => visits.get(node).map(Visit::score),
        }
    }

    fn insert_source(&mut self, node: NodeId) {
        match &mut self.state {
            VisitState::Trace { visited, .. } => {
                let wire = self.graph.wire(node);
                visited.insert(wire, (0, 0, None, wire));
            }
            VisitState::Fast(visits) => {
                visits.improve(node, 0, 0, None);
            }
        }
    }

    /// Record the arrival at `arc.node` from `from` if it scores below the best so far.
    #[inline]
    fn update_step(
        &mut self,
        arc: PipArc,
        cost: PathCost,
        penalty: PathCost,
        from: NodeId,
    ) -> bool {
        match &mut self.state {
            VisitState::Trace { visited, .. } => {
                let wire = self.graph.wire(arc.node);
                let improves = visited
                    .get(&wire)
                    .is_none_or(|&(old_cost, old_penalty, _, _)| {
                        cost + penalty < old_cost + old_penalty
                    });
                if improves {
                    let from = self.graph.wire(from);
                    visited.insert(wire, (cost, penalty, Some(arc.pip), from));
                }
                improves
            }
            VisitState::Fast(visits) => {
                visits.improve(arc.node, cost, penalty, Some((arc.pip, from)))
            }
        }
    }

    /// Mark `node` expanded; false if it already was.
    #[inline]
    fn expand(&mut self, node: NodeId) -> bool {
        match &mut self.state {
            VisitState::Trace { expanded, .. } => expanded.insert(self.graph.wire(node)),
            VisitState::Fast(visits) => {
                let visit = visits
                    .get_mut(node)
                    .expect("a node is seen before it is expanded");
                !std::mem::replace(&mut visit.expanded, true)
            }
        }
    }

    fn reconstruct_path(&self, end: NodeId) -> Option<Vec<PipId>> {
        match &self.state {
            VisitState::Trace { visited, .. } => {
                reconstruct_path_to(self.chipdb, visited, self.graph.wire(end))
            }
            VisitState::Fast(visits) => Some(visits.path_to(end)),
        }
    }

    fn into_trace_visited(self) -> FxHashMap<WireId, TraceVisit> {
        match self.state {
            VisitState::Trace { visited, .. } => visited,
            VisitState::Fast(_) => FxHashMap::default(),
        }
    }
}

#[derive(Clone, Copy)]
struct QueueEntry {
    node: NodeId,
    /// The tile wire the search entered the node through.
    at: WireId,
    cost: PathCost,
    penalty: PathCost,
    estimate: PathCost,
}

impl PartialEq for QueueEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for QueueEntry {}

impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        // Ties go to lower cost; the node and wire keys make the order total so pop order never
        // depends on the hash order sources were pushed in.
        other
            .estimate
            .cmp(&self.estimate)
            .then_with(|| other.cost.cmp(&self.cost))
            .then_with(|| other.penalty.cmp(&self.penalty))
            .then_with(|| other.node.cmp(&self.node))
            .then_with(|| other.at.raw().cmp(&self.at.raw()))
    }
}

/// A* from any of `src_wires` to `dst_wire`. Consecutive PIPs in the path may be
/// joined by an implicit free hop within one routing node.
pub fn astar_search<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    src_wires: &FxHashSet<WireId>,
    dst_wire: WireId,
    opts: &AStarOptions,
) -> AStarResult {
    let chipdb = ctx.chipdb();

    // Exhaustive callers pass a source as a placeholder `dst_wire`, so they must not
    // take this zero-length shortcut.
    if !opts.exhaustive && src_wires.contains(&dst_wire) {
        return AStarResult {
            path: Some(Vec::new()),
            trace: AStarTrace {
                visit_count: 0,
                max_visits: 0,
                best_score: 0,
                exit: AStarExit::Reached,
                min_approach: 0,
                visited: if opts.retain_trace {
                    let mut visited = FxHashMap::default();
                    visited.insert(dst_wire, (0, 0, None, dst_wire));
                    visited
                } else {
                    FxHashMap::default()
                },
                #[cfg(feature = "router-profile")]
                counters: Default::default(),
            },
        };
    }

    let init_cap = src_wires.len().saturating_mul(8).max(16);
    if opts.retain_trace {
        let trace = VisitState::Trace {
            visited: FxHashMap::with_capacity_and_hasher(init_cap, Default::default()),
            expanded: FxHashSet::with_capacity_and_hasher(init_cap, Default::default()),
        };
        let visited = Visited::new(chipdb, trace);
        return search(ctx, model, src_wires, dst_wire, opts, visited);
    }
    VISITS.with_borrow_mut(|visits| {
        visits.begin(chipdb.routing_graph().nodes());
        let visited = Visited::new(chipdb, VisitState::Fast(visits));
        search(ctx, model, src_wires, dst_wire, opts, visited)
    })
}

fn search<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    src_wires: &FxHashSet<WireId>,
    dst_wire: WireId,
    opts: &AStarOptions,
    mut visited: Visited,
) -> AStarResult {
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let dst_node = graph.node(dst_wire);
    let init_cap = src_wires.len().saturating_mul(8).max(16);
    let mut heap: BinaryHeap<QueueEntry> = BinaryHeap::with_capacity(init_cap);

    let grid_area = (chipdb.width() as usize) * (chipdb.height() as usize);
    let bboxes = model.bboxes();
    let (search_region, region_tiles) = build_search_region(chipdb, bboxes);
    let (dst_x, dst_y) = chipdb.tile_xy(dst_wire.tile());
    let min_manhattan = src_wires
        .iter()
        .map(|&src| {
            let (sx, sy) = chipdb.tile_xy(src.tile());
            ((sx - dst_x).abs() + (sy - dst_y).abs()) as usize
        })
        .min()
        .unwrap_or(0);
    let max_visits = opts
        .visit_limit
        .max_visits(|| default_visit_limit_for_search(grid_area, min_manhattan, region_tiles));

    #[cfg(feature = "router-profile")]
    let mut counters = crate::router::nroute::profile::SearchCounters {
        source_estimate: PathCost::MAX,
        ..Default::default()
    };
    for &src in src_wires {
        let hval = model.heuristic(ctx, src, dst_wire);
        #[cfg(feature = "router-profile")]
        {
            counters.pushes += 1;
            counters.source_estimate = counters.source_estimate.min(hval);
        }
        let node = graph.node(src);
        heap.push(QueueEntry {
            node,
            at: src,
            cost: 0,
            penalty: 0,
            estimate: hval,
        });
        visited.insert_source(node);
    }

    let mut visit_count: usize = 0;
    let mut best_score: PathCost = PathCost::MAX;
    let mut hit_visit_limit = false;
    let mut reached = false;
    let mut min_approach = usize::MAX;
    let stop_on_touch = opts.stop_on_first_touch && !opts.exhaustive;

    while let Some(entry) = heap.pop() {
        visit_count += 1;
        if visit_count > max_visits {
            hit_visit_limit = true;
            break;
        }

        let (ex, ey) = chipdb.tile_xy(entry.at.tile());
        min_approach = min_approach.min(((ex - dst_x).abs() + (ey - dst_y).abs()) as usize);

        if let Some(prev_score) = visited.score(entry.node) {
            if entry.cost + entry.penalty > prev_score {
                #[cfg(feature = "router-profile")]
                {
                    counters.stale_pops += 1;
                }
                continue;
            }
        }

        if !opts.exhaustive && entry.node == dst_node {
            best_score = entry.cost + entry.penalty;
            reached = true;
            #[cfg(feature = "router-profile")]
            {
                counters.reached_cost = entry.cost;
                counters.reached_penalty = entry.penalty;
            }
            break;
        }

        if !visited.expand(entry.node) {
            continue;
        }
        #[cfg(feature = "router-profile")]
        {
            counters.expanded += 1;
        }

        let mut touched_dst = false;
        'arcs: for arcs in graph.downhill(entry.node) {
            if !search_region.contains(arcs.tile_xy()) {
                continue;
            }
            for arc in arcs.iter() {
                let PipArc { pip, node, .. } = arc;
                if model.is_pip_blocked(ctx, pip) {
                    continue;
                }
                let next_wire = graph.wire(node);
                if model.is_blocked(ctx, next_wire) {
                    continue;
                }

                let new_cost = entry.cost + PathCost::from(model.pip_cost(ctx, &arc));
                let new_pen = entry.penalty + PathCost::from(model.wire_penalty(ctx, next_wire));
                if !visited.update_step(arc, new_cost, new_pen, entry.node) {
                    continue;
                }

                if stop_on_touch && node == dst_node {
                    touched_dst = true;
                    break 'arcs;
                }

                let at = chipdb.pip_dst_tile_wire(pip);
                let hval = model.heuristic(ctx, at, dst_wire);
                #[cfg(feature = "router-profile")]
                {
                    counters.pushes += 1;
                }
                heap.push(QueueEntry {
                    node,
                    at,
                    cost: new_cost,
                    penalty: new_pen,
                    estimate: (new_cost + new_pen).saturating_add(hval),
                });
            }
        }

        if touched_dst {
            best_score = visited.score(dst_node).unwrap_or(PathCost::MAX);
            reached = true;
            break;
        }
    }

    let exit = if reached {
        AStarExit::Reached
    } else if hit_visit_limit {
        AStarExit::VisitLimit
    } else {
        AStarExit::HeapDrained
    };

    let path = if reached {
        visited.reconstruct_path(dst_node)
    } else {
        None
    };

    AStarResult {
        path,
        trace: AStarTrace {
            visit_count,
            max_visits,
            best_score,
            exit,
            min_approach,
            visited: visited.into_trace_visited(),
            #[cfg(feature = "router-profile")]
            counters,
        },
    }
}

/// [`pip_cost`] of any pip. Searches use [`arc_cost`], which reads no chipdb.
pub fn default_pip_cost(ctx: &Context, pip: PipId) -> DelayT {
    pip_cost(ctx.pip_max_delay(pip))
}

/// [`pip_cost`] of an arc's pip.
#[inline]
pub fn arc_cost(ctx: &Context, arc: &PipArc) -> DelayT {
    pip_cost(ctx.arc_max_delay(arc))
}

/// Pip delay plus one, so every edge is strictly positive; shared by router and
/// lookahead so their costs agree.
#[inline]
pub const fn pip_cost(max_delay: DelayT) -> DelayT {
    max_delay + 1
}

/// What arriving at a goal wire of [`uphill_search_to`] costs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UphillGoal {
    /// A wire the net already holds; arriving is free, as for a forward search's source.
    Held,
    /// A wire the net would newly claim; arriving pays the model's wire penalty.
    Claimed,
}

/// Uniform-cost search uphill from `sink` to the cheapest wire `is_goal` classifies,
/// for a goal set with no single-destination heuristic. The chain runs source to sink.
pub fn uphill_search_to<M, G>(
    ctx: &Context,
    model: &M,
    sink: WireId,
    is_goal: G,
    visit_limit: VisitBudget,
) -> AStarResult
where
    M: PathCostModel,
    G: Fn(&Context, WireId) -> Option<UphillGoal>,
{
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let grid_area = (chipdb.width() as usize) * (chipdb.height() as usize);
    let (search_region, region_tiles) = build_search_region(chipdb, model.bboxes());
    let max_visits =
        visit_limit.max_visits(|| default_visit_limit_for_search(grid_area, 0, region_tiles));

    let mut heap: BinaryHeap<QueueEntry> = BinaryHeap::with_capacity(16);
    let mut steps: FxHashMap<WireId, (PipId, WireId)> = FxHashMap::default();
    let mut scores: FxHashMap<WireId, PathCost> = FxHashMap::default();
    let mut expanded: FxHashSet<WireId> = FxHashSet::default();
    heap.push(QueueEntry {
        node: graph.node(sink),
        at: sink,
        cost: 0,
        penalty: 0,
        estimate: 0,
    });
    scores.insert(sink, 0);

    let mut visit_count = 0usize;
    let mut hit_visit_limit = false;
    let mut goal: Option<(WireId, PathCost)> = None;
    while let Some(entry) = heap.pop() {
        visit_count += 1;
        if visit_count > max_visits {
            hit_visit_limit = true;
            break;
        }
        let wire = graph.wire(entry.node);
        let score = entry.cost + entry.penalty;
        if scores.get(&wire).is_some_and(|&prev| score > prev) {
            continue;
        }
        if wire != sink && is_goal(ctx, wire).is_some() {
            goal = Some((wire, score));
            break;
        }
        if !expanded.insert(wire) {
            continue;
        }
        let arcs = graph
            .uphill(entry.node)
            .filter(|arcs| search_region.contains(arcs.tile_xy()))
            .flat_map(|arcs| arcs.iter());
        for arc in arcs {
            let PipArc { pip, node, .. } = arc;
            if model.is_pip_blocked(ctx, pip) {
                continue;
            }
            let next_wire = graph.wire(node);
            if model.is_blocked(ctx, next_wire) {
                continue;
            }
            let new_cost = entry.cost + PathCost::from(model.pip_cost(ctx, &arc));
            let arrival = match is_goal(ctx, next_wire) {
                Some(UphillGoal::Held) => 0,
                Some(UphillGoal::Claimed) | None => model.wire_penalty(ctx, next_wire),
            };
            let new_pen = entry.penalty + PathCost::from(arrival);
            let new_score = new_cost + new_pen;
            match scores.entry(next_wire) {
                Entry::Occupied(mut slot) => {
                    if *slot.get() <= new_score {
                        continue;
                    }
                    slot.insert(new_score);
                }
                Entry::Vacant(slot) => {
                    slot.insert(new_score);
                }
            }
            steps.insert(next_wire, (pip, wire));
            heap.push(QueueEntry {
                node,
                at: chipdb.pip_src_tile_wire(pip),
                cost: new_cost,
                penalty: new_pen,
                estimate: new_score,
            });
        }
    }

    let (exit, best_score, path) = match goal {
        Some((wire, score)) => (
            AStarExit::Reached,
            score,
            Some(walk_steps_to_sink(&steps, wire, sink)),
        ),
        None if hit_visit_limit => (AStarExit::VisitLimit, PathCost::MAX, None),
        None => (AStarExit::HeapDrained, PathCost::MAX, None),
    };
    AStarResult {
        path,
        trace: AStarTrace {
            visit_count,
            max_visits,
            best_score,
            exit,
            min_approach: 0,
            visited: FxHashMap::default(),
            #[cfg(feature = "router-profile")]
            counters: Default::default(),
        },
    }
}

fn walk_steps_to_sink(
    steps: &FxHashMap<WireId, (PipId, WireId)>,
    goal: WireId,
    sink: WireId,
) -> Vec<PipId> {
    let mut pips = Vec::new();
    let mut cursor = goal;
    while cursor != sink {
        let &(pip, next) = steps
            .get(&cursor)
            .expect("every wire reached uphill records the pip it was reached through");
        pips.push(pip);
        cursor = next;
        assert!(
            pips.len() <= steps.len(),
            "the uphill step map holds a cycle"
        );
    }
    pips
}

/// The PIP chain ending at `end` in a traced `visited` map, for callers whose goal
/// is any wire of a set; `None` if `end` was not visited.
pub fn reconstruct_path_to(
    chipdb: &ChipDb,
    visited: &FxHashMap<WireId, TraceVisit>,
    end: WireId,
) -> Option<Vec<PipId>> {
    if !visited.contains_key(&end) {
        return None;
    }
    let mut pips: Vec<PipId> = Vec::new();
    let mut cursor = end;
    while let Some(&(_, _, pip, from)) = visited.get(&cursor) {
        match pip {
            Some(p) => {
                pips.push(p);
                cursor = chipdb.pip_src_wire(p);
            }
            None => {
                if from == cursor {
                    break;
                }
                cursor = from;
            }
        }
    }
    pips.reverse();
    Some(pips)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_mask_covers_the_union_and_is_sized_by_it() {
        let bb = |x0, y0, x1, y1| BoundingBox { x0, y0, x1, y1 };
        let boxes = [bb(10, 10, 11, 11), bb(11, 11, 13, 12), bb(-5, 12, 10, 12)];
        for (w, h) in [(20, 20), (10_000, 10_000)] {
            let (mask, covered) = RegionMask::from_boxes(&boxes, w, h);
            // x 0..=13, y 10..=12 whatever the grid: the device size must
            // not reach the per-search allocation.
            assert_eq!((mask.width, mask.height), (14, 3));
            assert_eq!(covered, 4 + 6 - 1 + 11);
            assert!(mask.contains(10, 10) && mask.contains(13, 12) && mask.contains(0, 12));
            assert!(!mask.contains(12, 10) && !mask.contains(0, 11) && !mask.contains(14, 12));
            assert!(!mask.contains(-1, 12) && !mask.contains(5, 9));
        }
    }

    #[test]
    fn queue_entry_orders_by_estimate_then_cost() {
        let a = QueueEntry {
            node: NodeId::from_raw(0),
            at: WireId::new(0, 0),
            cost: 10,
            penalty: 0,
            estimate: 100,
        };
        let b = QueueEntry {
            node: NodeId::from_raw(1),
            at: WireId::new(0, 1),
            cost: 5,
            penalty: 0,
            estimate: 100,
        };
        // Equal estimates: lower cost pops first, i.e. compares greater.
        assert!(b > a);

        let c = QueueEntry {
            node: NodeId::from_raw(2),
            at: WireId::new(0, 2),
            cost: 1000,
            penalty: 0,
            estimate: 50,
        };
        assert!(c > a);
        assert!(c > b);
    }

    #[test]
    fn default_visit_limit_scales_with_distance() {
        let grid_area = 10_000;
        let short = default_visit_limit_for_search(grid_area, 4, None);
        let long = default_visit_limit_for_search(grid_area, 80, None);
        assert!(short >= 10_000);
        assert!(long > short);
        assert!(long <= grid_area.saturating_mul(10));
    }

    #[test]
    fn default_visit_limit_respects_pruned_region() {
        let grid_area = 1_000_000;
        let unconstrained = default_visit_limit_for_search(grid_area, 60, None);
        let pruned = default_visit_limit_for_search(grid_area, 60, Some(64));
        assert!(pruned >= 10_000);
        assert!(pruned < unconstrained);
    }

    #[test]
    fn astar_options_default_retains_trace() {
        let opts = AStarOptions::default();
        assert!(opts.retain_trace);
        assert!(!opts.exhaustive);
        assert!(!opts.stop_on_first_touch);
        assert_eq!(opts.visit_limit, VisitBudget::Scaled);
    }
}
