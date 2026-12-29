//! nRoute's forward A*, with the sink's reverse cost-to-go extended only as far as the search
//! needs. Arrivals at settled nodes wait in the main heap under g + d. One group heap orders
//! those at unsettled nodes by g, as such a node u costs at least g + K - pi(u) >=
//! K + max(0, g - cap), where K is the reverse least key. Sources a field holds wait under
//! g = 0. A [`SinkSide`] search meets this one, so congestion near the sink costs no flood.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rustc_hash::FxHashSet;

use crate::chipdb::{NodeId, PipArc, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;

use super::cost_to_go::{CostToGo, Radius, Reach, ReverseSearch, UNREACHABLE};
use super::forward_field::ForwardField;
use super::sink_side::SinkSide;
use crate::router::search::astar::{AStarExit, PathCost, PathCostModel};
use crate::router::search::probe::{Probe, Stopwatch};
use crate::router::search::visits::Visits;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Arrival {
    cost: PathCost,
    penalty: PathCost,
    node: NodeId,
}

impl Arrival {
    fn score(self) -> PathCost {
        self.cost + self.penalty
    }
}

/// An arrival in the main heap, whose field order is the pop order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Ranked {
    estimate: PathCost,
    arrival: Arrival,
}

impl Ranked {
    fn new(arrival: Arrival, cost_to_go: DelayT) -> Self {
        Self {
            estimate: arrival.score().saturating_add(PathCost::from(cost_to_go)),
            arrival,
        }
    }
}

/// Whether the best arrival at a node waits in the group.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Queue {
    #[default]
    Main,
    Group,
}

thread_local! {
    static VISITS: RefCell<(Visits<Queue>, Visits<()>)> = RefCell::default();
}

pub struct ForwardResult {
    pub path: Option<Vec<PipId>>,
    pub pops: usize,
    pub best_score: PathCost,
    pub exit: AStarExit,
    pub probe: Probe,
}

struct Search<'a, M> {
    ctx: &'a Context,
    model: &'a M,
    main: BinaryHeap<Reverse<Ranked>>,
    group: BinaryHeap<Reverse<(PathCost, NodeId)>>,
    visits: &'a mut Visits<Queue>,
    sink_side: SinkSide<'a>,
    /// Sources the reverse search has yet to settle, when a field holds them.
    waiting_sources: usize,
    probe: Probe,
}

impl<M: PathCostModel> Search<'_, M> {
    fn offer(&mut self, reverse: &ReverseSearch, arrival: Arrival) {
        match reverse.reach(arrival.node) {
            Reach::Settled(distance) => {
                let ranked = Ranked::new(arrival, distance);
                if ranked.estimate >= self.sink_side.estimate_limit() {
                    return;
                }
                self.main.push(Reverse(ranked));
            }
            Reach::BeyondRadius => {
                self.group.push(Reverse((arrival.score(), arrival.node)));
                self.visits
                    .get_mut(arrival.node)
                    .expect("an offered arrival has a visit")
                    .state = Queue::Group;
            }
            Reach::Unreachable => return,
        }
        self.probe.count(|counters| counters.pushes += 1);
    }

    /// A lower bound on the g of every arrival still waiting for a settle,
    /// dropping entries a later arrival or a settle has replaced.
    fn least_waiting_score(&mut self) -> Option<PathCost> {
        if self.waiting_sources > 0 {
            return Some(0);
        }
        while let Some(&Reverse((score, node))) = self.group.peek() {
            let visit = self.visits.get(node).expect("a group entry has a visit");
            if visit.state == Queue::Group && visit.score() == score {
                return Some(score);
            }
            self.group.pop();
        }
        None
    }

    fn group_leads(&mut self, reverse: &ReverseSearch) -> bool {
        let Radius::Open(least_key) = reverse.least_key() else {
            return false;
        };
        let Some(score) = self.least_waiting_score() else {
            return false;
        };
        let beyond_cap = (score - PathCost::from(reverse.potential_cap())).max(0);
        let bound = PathCost::from(least_key).saturating_add(beyond_cap);
        bound < self.sink_side.estimate_limit()
            && self
                .main
                .peek()
                .is_none_or(|Reverse(ranked)| bound < ranked.estimate)
    }

    fn settle_while_group_leads(&mut self, reverse: &mut ReverseSearch) {
        let settling = Stopwatch::start();
        while self.group_leads(reverse) {
            if reverse.tighten() {
                continue;
            }
            let (node, distance) = reverse
                .settle_next()
                .expect("the group waits only while the radius is open");
            self.probe.count(|counters| counters.reverse_settled += 1);
            if reverse.holds_source(node) {
                self.waiting_sources -= 1;
                self.start(node, distance);
            } else if let Some(visit) = self.visits.get_mut(node) {
                if std::mem::take(&mut visit.state) == Queue::Group {
                    let arrival = Arrival {
                        node,
                        cost: visit.cost,
                        penalty: visit.penalty,
                    };
                    self.main.push(Reverse(Ranked::new(arrival, distance)));
                    self.probe.count(|counters| counters.group_moves += 1);
                }
            }
            if reverse.least_key() == Radius::Exhausted {
                self.waiting_sources = 0;
                for Reverse((_, node)) in self.group.drain() {
                    self.visits
                        .get_mut(node)
                        .expect("a group entry has a visit")
                        .state = Queue::Main;
                }
            }
        }
        self.probe
            .count(|counters| counters.reverse_elapsed += settling.elapsed());
    }

    fn source_arrival(&self, node: NodeId) -> Arrival {
        let wire = self.ctx.chipdb().routing_graph().wire(node);
        Arrival {
            node,
            cost: self.model.source_cost(wire),
            penalty: 0,
        }
    }

    /// Queue the source at `node`, whose cost-to-go is `distance`.
    fn start(&mut self, node: NodeId, distance: DelayT) {
        let arrival = self.source_arrival(node);
        self.record(arrival, None);
        self.main.push(Reverse(Ranked::new(arrival, distance)));
    }

    fn expand(&mut self, reverse: &ReverseSearch, from: Arrival) {
        let ctx = self.ctx;
        let graph = ctx.chipdb().routing_graph();
        for arcs in graph.downhill(from.node) {
            let (x, y) = arcs.tile_xy();
            if !self.model.bboxes()[0].contains(x, y) {
                continue;
            }
            for arc in arcs.iter() {
                let PipArc { pip, node, .. } = arc;
                if reverse.holds_source(node) || !ctx.check_pip_avail(pip) {
                    continue;
                }
                let next = graph.wire(node);
                if self.model.is_blocked(ctx, next) {
                    continue;
                }
                let arrival = Arrival {
                    node,
                    cost: from.cost + PathCost::from(self.model.pip_cost(ctx, &arc)),
                    penalty: from.penalty + PathCost::from(self.model.wire_penalty(ctx, next)),
                };
                if self.record(arrival, Some((pip, from.node))) {
                    self.offer(reverse, arrival);
                }
            }
        }
    }

    fn record(&mut self, arrival: Arrival, parent: Option<(PipId, NodeId)>) -> bool {
        let Arrival {
            node,
            cost,
            penalty,
        } = arrival;
        let improves = self.visits.improve(node, cost, penalty, parent);
        if improves {
            self.sink_side.meet(node, arrival.score());
        }
        improves
    }

    fn start_from(
        &mut self,
        sources: &FxHashSet<WireId>,
        settled: Option<Vec<(NodeId, DelayT)>>,
        reverse: &ReverseSearch,
    ) {
        if let Some(settled) = settled {
            if reverse.least_key() != Radius::Exhausted {
                self.waiting_sources = sources.len() - settled.len();
            }
            for (node, distance) in settled {
                self.start(node, distance);
            }
            return;
        }
        let chipdb = self.ctx.chipdb();
        for &source in sources {
            assert_eq!(
                chipdb.canonical_wire(source),
                source,
                "source {source:?} is a canonical wire"
            );
            let arrival = self.source_arrival(chipdb.routing_graph().node(source));
            self.record(arrival, None);
            self.offer(reverse, arrival);
        }
    }

    /// Expand arrivals until none can beat the best meeting, and count the pops.
    fn run(&mut self, reverse: &mut ReverseSearch) -> usize {
        let mut pops = 0;
        loop {
            self.sink_side
                .settle(self.ctx, self.model, reverse, self.visits);
            self.settle_while_group_leads(reverse);
            let limit = self.sink_side.estimate_limit();
            let next = self.main.pop();
            let Some(Reverse(Ranked { arrival, .. })) =
                next.filter(|Reverse(ranked)| ranked.estimate < limit)
            else {
                return pops;
            };
            pops += 1;
            let visit = self
                .visits
                .get_mut(arrival.node)
                .expect("a queued arrival has a visit");
            if visit.score() < arrival.score() {
                self.probe.count(|counters| counters.stale_pops += 1);
                continue;
            }
            if visit.expanded || self.sink_side.has_settled(arrival.node) {
                continue;
            }
            visit.expanded = true;
            self.probe.count(|counters| counters.expanded += 1);
            self.expand(reverse, arrival);
        }
    }

    /// The whole path through the node where both searches meet at least cost.
    fn meeting(&self) -> Option<Arrival> {
        let node = self.sink_side.meeting()?;
        let ahead = self
            .visits
            .get(node)
            .expect("both searches reached the meeting node");
        let behind = self.sink_side.arrival(node);
        Some(Arrival {
            cost: ahead.cost + behind.cost,
            penalty: ahead.penalty + behind.penalty,
            node,
        })
    }
}

/// The least estimate the queued sources give, for the profile.
fn source_estimate(
    queued: &BinaryHeap<Reverse<Ranked>>,
    sources: usize,
    least_key: Radius,
) -> PathCost {
    let waiting = match least_key {
        _ if queued.len() == sources => PathCost::MAX,
        Radius::Open(radius) => PathCost::from(radius),
        Radius::Exhausted => PathCost::from(UNREACHABLE),
    };
    queued
        .iter()
        .map(|Reverse(ranked)| ranked.estimate - ranked.arrival.cost)
        .fold(waiting, PathCost::min)
}

/// A* from `sources` to the sink of `cost_to_go` inside its box, under the
/// edge costs of `model`, with the reverse search directed by `field` when given. Optimal as
/// d is consistent and an arrival leaves the group only once its lower bound no longer leads.
/// Panics unless the box of `cost_to_go` covers `model`'s, every source is canonical and
/// `field` holds them all.
pub fn two_heap_search<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    sources: &FxHashSet<WireId>,
    cost_to_go: &mut CostToGo,
    field: Option<&mut ForwardField>,
) -> ForwardResult {
    let [search_box] = model.bboxes() else {
        panic!("a two-heap search keeps to one box");
    };
    assert!(
        cost_to_go.bbox().covers(search_box),
        "the forward search keeps to the box of its cost-to-go"
    );
    if let Some(field) = &field {
        assert_eq!(
            field.seeds(),
            sources.len(),
            "the forward field holds every source"
        );
    }
    let sink = cost_to_go.sink();
    if sources.contains(&sink) {
        let mut probe = Probe::default();
        probe.reach(|| vec![sink]);
        return ForwardResult {
            path: Some(Vec::new()),
            pops: 0,
            best_score: 0,
            exit: AStarExit::Reached,
            probe,
        };
    }
    VISITS.with_borrow_mut(|(visits, sink_visits)| {
        let nodes = ctx.chipdb().routing_graph().nodes();
        visits.begin(nodes);
        sink_visits.begin(nodes);
        search(ctx, model, sources, cost_to_go, field, visits, sink_visits)
    })
}

fn search<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    sources: &FxHashSet<WireId>,
    cost_to_go: &mut CostToGo,
    field: Option<&mut ForwardField>,
    visits: &mut Visits<Queue>,
    sink_visits: &mut Visits<()>,
) -> ForwardResult {
    let settles_before = field.as_deref().map_or(0, ForwardField::settles);
    let settled_sources = field
        .as_deref()
        .map(|field| cost_to_go.settled_sources(ctx, sources, field));
    let graph = ctx.chipdb().routing_graph();
    let sink_node = graph.node(cost_to_go.sink());
    let mut reverse = cost_to_go.reverse_search(ctx, field);
    let mut search = Search {
        ctx,
        model,
        main: BinaryHeap::new(),
        group: BinaryHeap::new(),
        visits,
        sink_side: SinkSide::new(sink_node, sink_visits),
        waiting_sources: 0,
        probe: Probe::default(),
    };
    search.start_from(sources, settled_sources, &reverse);
    search.probe.count(|counters| {
        counters.source_estimate =
            source_estimate(&search.main, sources.len(), reverse.least_key());
    });
    let pops = search.run(&mut reverse);
    let meeting = search.meeting();
    let path = meeting.map(|Arrival { node, .. }| {
        let mut pips = search.visits.path_to(node);
        pips.extend(search.sink_side.path_from(node));
        pips
    });
    search.probe.count(|counters| {
        counters.reverse_promoted = reverse.promoted();
        counters.field_settled = u32::try_from(reverse.field_settles() - settles_before)
            .expect("one search settles fewer than 2^32 field nodes");
    });
    let closing = Stopwatch::start();
    reverse.close();
    search.probe.count(|counters| {
        counters.reverse_elapsed += closing.elapsed();
        counters.rerun_cap = counters
            .source_estimate
            .min(PathCost::from(cost_to_go.unsettled_bound()));
        if let Some(arrival) = meeting {
            counters.reached_cost = arrival.cost;
            counters.reached_penalty = arrival.penalty;
        }
    });
    search.probe.reach(|| {
        let visits = search.visits.all().iter();
        visits.map(|visit| graph.wire(visit.node)).collect()
    });
    ForwardResult {
        path,
        pops,
        best_score: meeting.map_or(PathCost::MAX, Arrival::score),
        exit: match meeting {
            Some(_) => AStarExit::Reached,
            None => AStarExit::HeapDrained,
        },
        probe: search.probe,
    }
}
