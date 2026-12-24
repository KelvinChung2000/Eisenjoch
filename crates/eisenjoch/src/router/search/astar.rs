//! The shared A* / Dijkstra kernel over the routing graph. A long node's root can be far from
//! where the search is, so each queue entry also carries the tile wire it entered through, for
//! the region and the heuristic. Each node is expanded once, so the first pop is optimal only for
//! a consistent heuristic (`h(u) ≤ cost(u, v) + h(v)`, `h(dst) = 0`); admissibility is not enough.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rustc_hash::FxHashSet;

use crate::chipdb::{ChipDb, NodeId, PipArc, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;

use super::probe::Probe;
use super::visits::Visits;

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
    /// Stop when `dst_wire` is first reached rather than popped, trading optimality
    /// for speed.
    pub stop_on_first_touch: bool,
}

impl Default for AStarOptions {
    fn default() -> Self {
        Self {
            visit_limit: VisitBudget::Scaled,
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
    /// Nodes the search arrived at.
    pub visited: usize,
    pub probe: Probe,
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

impl SearchRegion<'_> {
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

thread_local! {
    static VISITS: RefCell<Visits<()>> = RefCell::default();
}

/// Runs `search` on this thread's visits, emptied; panics when one search runs inside another.
fn with_visits<R>(chipdb: &ChipDb, search: impl FnOnce(&mut Visits<()>) -> R) -> R {
    VISITS.with_borrow_mut(|visits| {
        visits.begin(chipdb.routing_graph().nodes());
        search(visits)
    })
}

/// Pops by estimate, then cost. The node and wire keys make the order total, so pop order never
/// depends on the hash order sources were pushed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct QueueEntry {
    estimate: PathCost,
    cost: PathCost,
    penalty: PathCost,
    node: NodeId,
    /// The tile wire the search entered the node through.
    at: WireId,
}

const MIN_QUEUE_CAPACITY: usize = 16;

#[derive(Clone, Copy, PartialEq, Eq)]
enum StopRule {
    DstPopped,
    DstTouched,
    HeapDrained,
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
    if src_wires.contains(&dst_wire) {
        return AStarResult {
            path: Some(Vec::new()),
            trace: AStarTrace {
                visit_count: 0,
                max_visits: 0,
                best_score: 0,
                exit: AStarExit::Reached,
                min_approach: 0,
                visited: 1,
                probe: Probe::default(),
            },
        };
    }
    let stop = if opts.stop_on_first_touch {
        StopRule::DstTouched
    } else {
        StopRule::DstPopped
    };
    let chipdb = ctx.chipdb();
    with_visits(chipdb, |visits| {
        let request = SearchRequest {
            src_wires,
            dst_wire,
            visit_limit: opts.visit_limit,
            stop,
        };
        let trace = search(ctx, model, &request, visits);
        let path = (trace.exit == AStarExit::Reached)
            .then(|| visits.path_to(chipdb.routing_graph().node(dst_wire)));
        AStarResult { path, trace }
    })
}

/// Searches from `src_wires` with the heuristic toward `toward` until the heap drains or
/// `visit_limit` is spent, then reads the result off the visits with `harvest`.
pub fn astar_flood<M: PathCostModel, R>(
    ctx: &Context,
    model: &M,
    src_wires: &FxHashSet<WireId>,
    toward: WireId,
    visit_limit: VisitBudget,
    harvest: impl FnOnce(&Visits<()>) -> R,
) -> R {
    with_visits(ctx.chipdb(), |visits| {
        let request = SearchRequest {
            src_wires,
            dst_wire: toward,
            visit_limit,
            stop: StopRule::HeapDrained,
        };
        search(ctx, model, &request, visits);
        harvest(visits)
    })
}

struct SearchRequest<'a> {
    src_wires: &'a FxHashSet<WireId>,
    dst_wire: WireId,
    visit_limit: VisitBudget,
    stop: StopRule,
}

fn search<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    request: &SearchRequest,
    visits: &mut Visits<()>,
) -> AStarTrace {
    let &SearchRequest {
        src_wires,
        dst_wire,
        visit_limit,
        stop,
    } = request;
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let dst_node = graph.node(dst_wire);
    let (dst_x, dst_y) = chipdb.tile_xy(dst_wire.tile());
    let distance = |wire: WireId| {
        let (x, y) = chipdb.tile_xy(wire.tile());
        ((x - dst_x).abs() + (y - dst_y).abs()) as usize
    };
    let (search_region, region_tiles) = build_search_region(chipdb, model.bboxes());
    let max_visits = visit_limit.max_visits(|| {
        let nearest = src_wires.iter().map(|&src| distance(src)).min();
        default_visit_limit_for_search(grid_area(chipdb), nearest.unwrap_or(0), region_tiles)
    });

    let mut heap: BinaryHeap<Reverse<QueueEntry>> =
        BinaryHeap::with_capacity(src_wires.len().saturating_mul(8).max(MIN_QUEUE_CAPACITY));
    let mut probe = Probe::default();
    probe.count(|counters| counters.source_estimate = PathCost::MAX);
    for &src in src_wires {
        let estimate = model.heuristic(ctx, src, dst_wire);
        probe.count(|counters| {
            counters.pushes += 1;
            counters.source_estimate = counters.source_estimate.min(estimate);
        });
        let node = graph.node(src);
        heap.push(Reverse(QueueEntry {
            estimate,
            cost: 0,
            penalty: 0,
            node,
            at: src,
        }));
        visits.improve(node, 0, 0, None);
    }

    let mut visit_count: usize = 0;
    let mut min_approach = usize::MAX;
    let mut finish = None;
    let exit = 'search: loop {
        let Some(Reverse(entry)) = heap.pop() else {
            break AStarExit::HeapDrained;
        };
        visit_count += 1;
        if visit_count > max_visits {
            break AStarExit::VisitLimit;
        }
        min_approach = min_approach.min(distance(entry.at));

        let score = entry.cost + entry.penalty;
        let visit = visits
            .get_mut(entry.node)
            .expect("a queued node has a visit");
        if score > visit.score() {
            probe.count(|counters| counters.stale_pops += 1);
            continue;
        }
        if entry.node == dst_node && stop != StopRule::HeapDrained {
            finish = Some(score);
            probe.count(|counters| {
                counters.reached_cost = entry.cost;
                counters.reached_penalty = entry.penalty;
            });
            break AStarExit::Reached;
        }
        if std::mem::replace(&mut visit.expanded, true) {
            continue;
        }
        probe.count(|counters| counters.expanded += 1);

        for arcs in graph.downhill(entry.node) {
            if !search_region.contains(arcs.tile_xy()) {
                continue;
            }
            for arc in arcs.iter() {
                let PipArc { pip, node, .. } = arc;
                if !ctx.check_pip_avail(pip) {
                    continue;
                }
                let next_wire = graph.wire(node);
                if model.is_blocked(ctx, next_wire) {
                    continue;
                }

                let cost = entry.cost + PathCost::from(model.pip_cost(ctx, &arc));
                let penalty = entry.penalty + PathCost::from(model.wire_penalty(ctx, next_wire));
                if !visits.improve(node, cost, penalty, Some((pip, entry.node))) {
                    continue;
                }
                if node == dst_node && stop == StopRule::DstTouched {
                    finish = Some(cost + penalty);
                    break 'search AStarExit::Reached;
                }

                let at = chipdb.pip_dst_tile_wire(pip);
                let to_dst = model.heuristic(ctx, at, dst_wire);
                probe.count(|counters| counters.pushes += 1);
                heap.push(Reverse(QueueEntry {
                    estimate: (cost + penalty).saturating_add(to_dst),
                    cost,
                    penalty,
                    node,
                    at,
                }));
            }
        }
    };
    AStarTrace {
        visit_count,
        max_visits,
        best_score: finish.unwrap_or(PathCost::MAX),
        exit,
        min_approach,
        visited: visits.iter().len(),
        probe,
    }
}

fn grid_area(chipdb: &ChipDb) -> usize {
    (chipdb.width() as usize) * (chipdb.height() as usize)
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
    with_visits(ctx.chipdb(), |visits| {
        uphill_search(ctx, model, sink, is_goal, visit_limit, visits)
    })
}

fn uphill_search<M, G>(
    ctx: &Context,
    model: &M,
    sink: WireId,
    is_goal: G,
    visit_limit: VisitBudget,
    visits: &mut Visits<()>,
) -> AStarResult
where
    M: PathCostModel,
    G: Fn(&Context, WireId) -> Option<UphillGoal>,
{
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let sink_node = graph.node(sink);
    let (search_region, region_tiles) = build_search_region(chipdb, model.bboxes());
    let max_visits = visit_limit
        .max_visits(|| default_visit_limit_for_search(grid_area(chipdb), 0, region_tiles));

    let mut heap: BinaryHeap<Reverse<QueueEntry>> = BinaryHeap::with_capacity(MIN_QUEUE_CAPACITY);
    heap.push(Reverse(QueueEntry {
        estimate: 0,
        cost: 0,
        penalty: 0,
        node: sink_node,
        at: sink,
    }));
    visits.improve(sink_node, 0, 0, None);

    let mut visit_count = 0usize;
    let mut goal = None;
    let exit = loop {
        let Some(Reverse(entry)) = heap.pop() else {
            break AStarExit::HeapDrained;
        };
        visit_count += 1;
        if visit_count > max_visits {
            break AStarExit::VisitLimit;
        }
        let score = entry.cost + entry.penalty;
        let visit = visits
            .get_mut(entry.node)
            .expect("a queued node has a visit");
        if score > visit.score() {
            continue;
        }
        if entry.node != sink_node && is_goal(ctx, graph.wire(entry.node)).is_some() {
            goal = Some((entry.node, score));
            break AStarExit::Reached;
        }
        if std::mem::replace(&mut visit.expanded, true) {
            continue;
        }
        let arcs = graph
            .uphill(entry.node)
            .filter(|arcs| search_region.contains(arcs.tile_xy()))
            .flat_map(|arcs| arcs.iter());
        for arc in arcs {
            let PipArc { pip, node, .. } = arc;
            if !ctx.check_pip_avail(pip) {
                continue;
            }
            let next_wire = graph.wire(node);
            if model.is_blocked(ctx, next_wire) {
                continue;
            }
            let cost = entry.cost + PathCost::from(model.pip_cost(ctx, &arc));
            let arrival = match is_goal(ctx, next_wire) {
                Some(UphillGoal::Held) => 0,
                Some(UphillGoal::Claimed) | None => model.wire_penalty(ctx, next_wire),
            };
            let penalty = entry.penalty + PathCost::from(arrival);
            if visits.improve(node, cost, penalty, Some((pip, entry.node))) {
                heap.push(Reverse(QueueEntry {
                    estimate: cost + penalty,
                    cost,
                    penalty,
                    node,
                    at: chipdb.pip_src_tile_wire(pip),
                }));
            }
        }
    };

    AStarResult {
        path: goal.map(|(node, _)| visits.pips_back_from(node).collect()),
        trace: AStarTrace {
            visit_count,
            max_visits,
            best_score: goal.map_or(PathCost::MAX, |(_, score)| score),
            exit,
            min_approach: 0,
            visited: visits.iter().len(),
            probe: Probe::default(),
        },
    }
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
            assert_eq!(
                (mask.width, mask.height),
                (14, 3),
                "the mask spans the boxes, not the {w} x {h} device"
            );
            assert_eq!(covered, 4 + 6 - 1 + 11);
            assert!(mask.contains(10, 10) && mask.contains(13, 12) && mask.contains(0, 12));
            assert!(!mask.contains(12, 10) && !mask.contains(0, 11) && !mask.contains(14, 12));
            assert!(!mask.contains(-1, 12) && !mask.contains(5, 9));
        }
    }

    #[test]
    fn the_queue_pops_by_estimate_then_cost() {
        let entry = |node, cost, estimate| QueueEntry {
            estimate,
            cost,
            penalty: 0,
            node: NodeId::from_raw(node),
            at: WireId::new(0, 0),
        };
        let (dear, cheap, near) = (entry(0, 10, 100), entry(1, 5, 100), entry(2, 1000, 50));
        let mut queue = BinaryHeap::from([dear, cheap, near].map(Reverse));
        let popped: Vec<QueueEntry> =
            std::iter::from_fn(|| queue.pop().map(|Reverse(entry)| entry)).collect();
        assert_eq!(popped, [near, cheap, dear]);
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
}
