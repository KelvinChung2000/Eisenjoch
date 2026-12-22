//! Fastest timed routes between wires of an empty device, by Dijkstra over
//! routing nodes in (late, early) order.

use std::sync::Mutex;

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use zerocopy::FromZeros;

use super::interconnect::{ClasslessPips, DelayBounds, PipDelays};
use crate::chipdb::{ChipDb, NodeId, NodeMap, PipArc, RoutingGraph, WireId};
use crate::common::{BucketQueue, DelayT};

/// Unknown sinks of one source from which a single search over all of them
/// replaces one bidirectional search per sink.
const SHARED_SEARCH_SINKS: usize = 16;

/// A delay packed so that integer order is (late, early) order and integer
/// addition adds both bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, FromZeros)]
struct Distance(u64);

impl Distance {
    const ZERO: Self = Self(0);

    fn new(delay: DelayBounds) -> Self {
        assert!(
            delay.early_ps >= 0 && delay.late_ps >= 0,
            "a pip delay is non-negative, got {delay:?}"
        );
        Self::pack(delay.late_ps, delay.early_ps.unsigned_abs())
    }

    fn pack(late_ps: DelayT, early_ps: u32) -> Self {
        Self((u64::from(late_ps.unsigned_abs()) << 32) | u64::from(early_ps))
    }

    fn late_ps(self) -> DelayT {
        (self.0 >> 32) as DelayT
    }

    fn plus(self, rest: Self) -> Self {
        Self(self.0 + rest.0)
    }

    fn bounds(self) -> DelayBounds {
        let ps = |bits: u32| DelayT::try_from(bits).expect("a route delay fits DelayT");
        DelayBounds {
            early_ps: ps(self.0 as u32),
            late_ps: ps((self.0 >> 32) as u32),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Downhill,
    Uphill,
}

/// One Dijkstra search from an origin node.
#[derive(Debug)]
struct Search {
    direction: Direction,
    labels: NodeMap<Distance>,
    frontier: BucketQueue<(u32, NodeId)>,
}

impl Search {
    fn new(direction: Direction) -> Self {
        Self {
            direction,
            labels: NodeMap::default(),
            frontier: BucketQueue::default(),
        }
    }

    fn restart(&mut self, nodes: usize, span: usize, origin: NodeId) {
        self.labels.reset(nodes);
        self.frontier.reset(span, 0);
        self.relax(origin, Distance::ZERO);
    }

    #[inline]
    fn label(&self, node: NodeId) -> Option<Distance> {
        self.labels.get(node).copied()
    }

    /// Label `node` if `distance` improves on what it has; true if it did.
    #[inline]
    fn relax(&mut self, node: NodeId, distance: Distance) -> bool {
        let improves = self.label(node).is_none_or(|label| distance < label);
        if improves {
            self.labels.insert(node, distance);
            self.frontier
                .push(distance.late_ps(), (distance.0 as u32, node));
        }
        improves
    }

    /// The nearest node left to settle, dropping superseded entries on the way.
    fn nearest(&mut self) -> Option<(Distance, NodeId)> {
        let Self {
            labels, frontier, ..
        } = self;
        let (late_ps, (early_ps, node)) = frontier.peek(|late_ps, (early_ps, node)| {
            labels.get(node) == Some(&Distance::pack(late_ps, early_ps))
        })?;
        Some((Distance::pack(late_ps, early_ps), node))
    }

    /// Settle `nearest`, what [`Self::nearest`] returned, and call `improved`
    /// with every node it gives a better label.
    fn settle(
        &mut self,
        graph: &RoutingGraph,
        delays: &[Option<Distance>],
        (distance, node): (Distance, NodeId),
        mut improved: impl FnMut(NodeId, Distance),
    ) {
        self.frontier.pop();
        let direction = self.direction;
        let mut relax = |arc: PipArc| {
            if let Some(delay) = delays[arc.class.index()] {
                let distance = distance.plus(delay);
                if self.relax(arc.node, distance) {
                    improved(arc.node, distance);
                }
            }
        };
        match direction {
            Direction::Downhill => graph
                .downhill(node)
                .for_each(|arcs| arcs.iter().for_each(&mut relax)),
            Direction::Uphill => graph
                .uphill(node)
                .for_each(|arcs| arcs.iter().for_each(&mut relax)),
        }
    }
}

/// One more than the late delay of the slowest arc.
fn span(delays: &[Option<Distance>]) -> usize {
    let slowest = delays.iter().flatten().map(|delay| delay.late_ps()).max();
    slowest.unwrap_or(0) as usize + 1
}

#[derive(Debug)]
struct SearchArena {
    forward: Search,
    backward: Search,
}

impl SearchArena {
    fn new() -> Self {
        Self {
            forward: Search::new(Direction::Downhill),
            backward: Search::new(Direction::Uphill),
        }
    }

    /// Bidirectional search that grows the side with the smaller frontier.
    fn between(
        &mut self,
        graph: &RoutingGraph,
        delays: &[Option<Distance>],
        source: WireId,
        sink: WireId,
    ) -> Option<DelayBounds> {
        let Self { forward, backward } = self;
        let (source, sink) = (graph.node(source), graph.node(sink));
        forward.restart(graph.nodes(), span(delays), source);
        backward.restart(graph.nodes(), span(delays), sink);
        let mut best = (source == sink).then_some(Distance::ZERO);
        while let (Some(ahead), Some(behind)) = (forward.nearest(), backward.nearest()) {
            if best.is_some_and(|best| ahead.0.plus(behind.0) >= best) {
                break;
            }
            let (expanding, nearest, opposite) =
                match forward.frontier.len() <= backward.frontier.len() {
                    true => (&mut *forward, ahead, &*backward),
                    false => (&mut *backward, behind, &*forward),
                };
            expanding.settle(graph, delays, nearest, |node, distance| {
                if let Some(rest) = opposite.label(node) {
                    let through = distance.plus(rest);
                    best = Some(best.map_or(through, |best| best.min(through)));
                }
            });
        }
        best.map(Distance::bounds)
    }

    /// One forward search that ends once every sink has settled.
    fn reach(
        &mut self,
        graph: &RoutingGraph,
        delays: &[Option<Distance>],
        source: WireId,
        sinks: &[WireId],
    ) -> Vec<Option<DelayBounds>> {
        let search = &mut self.forward;
        let sinks: Vec<NodeId> = sinks.iter().map(|&sink| graph.node(sink)).collect();
        let mut unsettled: FxHashSet<NodeId> = sinks.iter().copied().collect();
        search.restart(graph.nodes(), span(delays), graph.node(source));
        while let Some(nearest) = search.nearest() {
            unsettled.remove(&nearest.1);
            if unsettled.is_empty() {
                break;
            }
            search.settle(graph, delays, nearest, |_, _| {});
        }
        sinks
            .into_iter()
            .map(|sink| search.label(sink).map(Distance::bounds))
            .collect()
    }
}

/// Delays [`PlacedEstimate::ExactSearch`](super::PlacedEstimate::ExactSearch) has found
/// between two wires at one speed grade, `None` where no timed path exists.
#[derive(Debug, Default)]
pub struct SearchedDelays {
    pairs: Mutex<FxHashMap<(ClasslessPips, WireId, WireId), Option<DelayBounds>>>,
    idle: Mutex<Vec<SearchArena>>,
}

impl SearchedDelays {
    /// The delay from `source` to each of `sinks`, searching only for those not yet known.
    pub(super) fn delays_to(
        &self,
        chipdb: &ChipDb,
        pips: &PipDelays,
        source: WireId,
        sinks: &[WireId],
    ) -> Vec<Option<DelayBounds>> {
        let key = |sink| (pips.classless(), source, sink);
        let pairs = || {
            self.pairs
                .lock()
                .expect("no thread panics while it holds the pairs")
        };
        let unknown: Vec<WireId> = {
            let known = pairs();
            let unknown = sinks
                .iter()
                .filter(|&&sink| !known.contains_key(&key(sink)));
            unknown.copied().collect()
        };
        let graph = chipdb.routing_graph();
        let delays: Vec<Option<Distance>> = pips
            .arc_delays(graph)
            .into_iter()
            .map(|delay| delay.map(Distance::new))
            .collect();
        let found = if unknown.len() >= SHARED_SEARCH_SINKS {
            self.with_arena(|arena| arena.reach(graph, &delays, source, &unknown))
        } else {
            unknown
                .par_iter()
                .map(|&sink| self.with_arena(|arena| arena.between(graph, &delays, source, sink)))
                .collect()
        };
        let mut known = pairs();
        known.extend(unknown.into_iter().map(key).zip(found));
        sinks.iter().map(|&sink| known[&key(sink)]).collect()
    }

    /// Free the arrays kept for the next search. The delays found stay known.
    pub(crate) fn release_arenas(&self) {
        self.idle
            .lock()
            .expect("no thread panics while it holds the arenas")
            .clear();
    }

    fn with_arena<T>(&self, search: impl FnOnce(&mut SearchArena) -> T) -> T {
        let idle = || {
            self.idle
                .lock()
                .expect("no thread panics while it holds the arenas")
        };
        let taken = idle().pop();
        let mut arena = taken.unwrap_or_else(SearchArena::new);
        let found = search(&mut arena);
        idle().push(arena);
        found
    }
}
