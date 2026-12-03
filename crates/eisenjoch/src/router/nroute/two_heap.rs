//! nRoute's forward A*, with the sink's reverse cost-to-go extended only as
//! far as the search needs. Arrivals at settled nodes wait in the main heap
//! under g + d. Arrivals at unsettled nodes share h = radius, so one group
//! heap orders them by g. The reverse search settles while the group's least
//! g + radius is below the main heap's least key.

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::{DenseWire, WireId};
use crate::common::DelayT;
use crate::context::Context;

use super::cost_to_go::{CostToGo, Radius, Reach, ReverseSearch};
use crate::router::search::astar::{
    reconstruct_path_to, AStarExit, AStarResult, AStarTrace, PathCost, PathCostModel, TraceVisit,
};

#[derive(Clone, Copy)]
struct Arrival {
    wire: WireId,
    at: WireId,
    cost: PathCost,
    penalty: PathCost,
}

impl Arrival {
    fn score(self) -> PathCost {
        self.cost + self.penalty
    }
}

#[derive(Clone, Copy)]
struct Ranked {
    arrival: Arrival,
    estimate: PathCost,
}

impl Ranked {
    fn new(arrival: Arrival, cost_to_go: DelayT) -> Self {
        Self {
            arrival,
            estimate: arrival.score().saturating_add(PathCost::from(cost_to_go)),
        }
    }
}

impl PartialEq for Ranked {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for Ranked {}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Ranked {
    fn cmp(&self, other: &Self) -> Ordering {
        let (mine, theirs) = (self.arrival, other.arrival);
        other
            .estimate
            .cmp(&self.estimate)
            .then_with(|| theirs.cost.cmp(&mine.cost))
            .then_with(|| theirs.penalty.cmp(&mine.penalty))
            .then_with(|| theirs.wire.raw().cmp(&mine.wire.raw()))
            .then_with(|| theirs.at.raw().cmp(&mine.at.raw()))
    }
}

/// Arrivals at nodes the reverse search has not settled, keyed by g.
#[derive(Default)]
struct Group {
    heap: BinaryHeap<Reverse<(PathCost, DenseWire, u64)>>,
    waiting: FxHashMap<DenseWire, Vec<(WireId, WireId)>>,
}

impl Group {
    fn push(&mut self, node: DenseWire, arrival: Arrival) {
        self.heap
            .push(Reverse((arrival.score(), node, arrival.wire.raw())));
        let waiting = self.waiting.entry(node).or_default();
        match waiting.iter_mut().find(|(wire, _)| *wire == arrival.wire) {
            Some(slot) => slot.1 = arrival.at,
            None => waiting.push((arrival.wire, arrival.at)),
        }
    }

    fn least_score(&mut self, visited: &FxHashMap<WireId, TraceVisit>) -> Option<PathCost> {
        while let Some(&Reverse((score, node, wire))) = self.heap.peek() {
            let (cost, penalty, _, _) = visited[&WireId::from_raw(wire)];
            if self.waiting.contains_key(&node) && cost + penalty == score {
                return Some(score);
            }
            self.heap.pop();
        }
        None
    }

    fn take(&mut self, node: DenseWire) -> Vec<(WireId, WireId)> {
        self.waiting.remove(&node).unwrap_or_default()
    }

    fn clear(&mut self) {
        self.heap.clear();
        self.waiting.clear();
    }
}

struct Search<'a, M> {
    ctx: &'a Context,
    model: &'a M,
    main: BinaryHeap<Ranked>,
    group: Group,
    visited: FxHashMap<WireId, TraceVisit>,
    #[cfg(feature = "router-profile")]
    counters: super::profile::SearchCounters,
}

impl<M: PathCostModel> Search<'_, M> {
    #[cfg_attr(not(feature = "router-profile"), allow(clippy::needless_return))]
    fn offer(&mut self, reverse: &ReverseSearch, arrival: Arrival) {
        let node = reverse.node(self.ctx.chipdb().canonical_wire(arrival.at));
        match reverse.reach(node) {
            Reach::Settled(distance) => self.main.push(Ranked::new(arrival, distance)),
            Reach::BeyondRadius => self.group.push(node, arrival),
            Reach::Unreachable => return,
        }
        #[cfg(feature = "router-profile")]
        {
            self.counters.pushes += 1;
        }
    }

    fn group_leads(&mut self, reverse: &ReverseSearch) -> bool {
        let Radius::Open(radius) = reverse.radius() else {
            return false;
        };
        let Some(score) = self.group.least_score(&self.visited) else {
            return false;
        };
        self.main
            .peek()
            .is_none_or(|ranked| score.saturating_add(PathCost::from(radius)) < ranked.estimate)
    }

    fn settle_while_group_leads(&mut self, reverse: &mut ReverseSearch) {
        while self.group_leads(reverse) {
            let (node, distance) = reverse
                .settle_next(self.ctx)
                .expect("the group waits only while the radius is open");
            #[cfg(feature = "router-profile")]
            {
                self.counters.reverse_settled += 1;
            }
            for (wire, at) in self.group.take(node) {
                let (cost, penalty, _, _) = self.visited[&wire];
                let arrival = Arrival {
                    wire,
                    at,
                    cost,
                    penalty,
                };
                self.main.push(Ranked::new(arrival, distance));
                #[cfg(feature = "router-profile")]
                {
                    self.counters.group_moves += 1;
                }
            }
            if reverse.radius() == Radius::Exhausted {
                self.group.clear();
            }
        }
    }

    fn expand(&mut self, reverse: &ReverseSearch, from: Arrival) {
        let ctx = self.ctx;
        let chipdb = ctx.chipdb();
        let bbox = *reverse.bbox();
        chipdb.pips_downhill_cb(from.wire, |pip| {
            let (x, y) = chipdb.tile_xy(pip.tile());
            if !bbox.contains(x, y) || !ctx.check_pip_avail(pip) {
                return;
            }
            let next = chipdb.pip_dst_wire(pip);
            if self.model.is_blocked(ctx, next) {
                return;
            }
            let arrival = Arrival {
                wire: next,
                at: chipdb.pip_dst_tile_wire(pip),
                cost: from.cost + PathCost::from(self.model.pip_cost(ctx, pip)),
                penalty: from.penalty + PathCost::from(self.model.wire_penalty(ctx, next)),
            };
            if self
                .visited
                .get(&next)
                .is_some_and(|&(cost, penalty, _, _)| cost + penalty <= arrival.score())
            {
                return;
            }
            self.visited
                .insert(next, (arrival.cost, arrival.penalty, Some(pip), from.wire));
            self.offer(reverse, arrival);
        });
    }
}

/// A* from `sources` to the sink of `cost_to_go` inside its box, under the
/// edge costs of `model`; `cost_to_go` supplies h, so `model`'s heuristic is
/// unused. Optimal because h = min(d, radius) is consistent at every step and
/// only grows. Panics unless `model`'s one box is the box of `cost_to_go`.
pub fn two_heap_search<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    sources: &FxHashSet<WireId>,
    cost_to_go: &mut CostToGo,
) -> AStarResult {
    assert_eq!(
        model.bboxes(),
        std::slice::from_ref(cost_to_go.bbox()),
        "the forward search keeps to the box of its cost-to-go"
    );
    let chipdb = ctx.chipdb();
    let sink = cost_to_go.sink();
    if sources.contains(&sink) {
        return AStarResult {
            path: Some(Vec::new()),
            trace: AStarTrace {
                visit_count: 0,
                max_visits: usize::MAX,
                best_score: 0,
                exit: AStarExit::Reached,
                min_approach: 0,
                visited: FxHashMap::from_iter([(sink, (0, 0, None, sink))]),
                #[cfg(feature = "router-profile")]
                counters: Default::default(),
            },
        };
    }

    let mut reverse = cost_to_go.reverse_search();
    let mut search = Search {
        ctx,
        model,
        main: BinaryHeap::new(),
        group: Group::default(),
        visited: FxHashMap::default(),
        #[cfg(feature = "router-profile")]
        counters: super::profile::SearchCounters {
            source_estimate: PathCost::MAX,
            ..Default::default()
        },
    };
    for &source in sources {
        search.visited.insert(source, (0, 0, None, source));
        let arrival = Arrival {
            wire: source,
            at: source,
            cost: 0,
            penalty: 0,
        };
        #[cfg(feature = "router-profile")]
        {
            let node = reverse.node(chipdb.canonical_wire(source));
            let estimate = match (reverse.reach(node), reverse.radius()) {
                (Reach::Settled(distance), _) => distance,
                (Reach::BeyondRadius, Radius::Open(radius)) => radius,
                (Reach::BeyondRadius, Radius::Exhausted) | (Reach::Unreachable, _) => {
                    super::cost_to_go::UNREACHABLE
                }
            };
            search.counters.source_estimate = search
                .counters
                .source_estimate
                .min(PathCost::from(estimate));
        }
        search.offer(&reverse, arrival);
    }

    let (sink_x, sink_y) = chipdb.tile_xy(sink.tile());
    let mut expanded: FxHashSet<WireId> = FxHashSet::default();
    let mut visit_count = 0usize;
    let mut min_approach = usize::MAX;
    let reached = loop {
        #[cfg(feature = "router-profile")]
        let settling = std::time::Instant::now();
        search.settle_while_group_leads(&mut reverse);
        #[cfg(feature = "router-profile")]
        {
            search.counters.reverse_elapsed += settling.elapsed();
        }
        let Some(Ranked { arrival, .. }) = search.main.pop() else {
            break None;
        };
        visit_count += 1;
        let (x, y) = chipdb.tile_xy(arrival.at.tile());
        min_approach = min_approach.min(((x - sink_x).abs() + (y - sink_y).abs()) as usize);
        let (cost, penalty, _, _) = search.visited[&arrival.wire];
        if cost + penalty < arrival.score() {
            #[cfg(feature = "router-profile")]
            {
                search.counters.stale_pops += 1;
            }
            continue;
        }
        if arrival.wire == sink {
            break Some(arrival);
        }
        if !expanded.insert(arrival.wire) {
            continue;
        }
        #[cfg(feature = "router-profile")]
        {
            search.counters.expanded += 1;
        }
        search.expand(&reverse, arrival);
    };
    #[cfg(feature = "router-profile")]
    let closing = std::time::Instant::now();
    reverse.close();
    #[cfg(feature = "router-profile")]
    {
        search.counters.reverse_elapsed += closing.elapsed();
        if let Some(arrival) = reached {
            search.counters.reached_cost = arrival.cost;
            search.counters.reached_penalty = arrival.penalty;
        }
    }

    AStarResult {
        path: reached.map(|_| {
            reconstruct_path_to(chipdb, &search.visited, sink).expect("a reached sink has a visit")
        }),
        trace: AStarTrace {
            visit_count,
            max_visits: usize::MAX,
            best_score: reached.map_or(PathCost::MAX, Arrival::score),
            exit: match reached {
                Some(_) => AStarExit::Reached,
                None => AStarExit::HeapDrained,
            },
            min_approach,
            visited: search.visited,
            #[cfg(feature = "router-profile")]
            counters: search.counters,
        },
    }
}
