//! nRoute's forward A*, with the sink's reverse cost-to-go extended only as
//! far as the search needs. Arrivals at settled nodes wait in the main heap
//! under g + d. An arrival at an unsettled node u costs at least
//! g + K - pi(u) >= K + max(0, g - cap), where K is the reverse least key, so one
//! group heap orders them by g. The reverse search settles while that bound leads.
//! Sources the field holds wait outside both heaps, under g = 0, until settled.
//! A [`SinkSide`] search meets it, so congestion near the sink costs no flood.

use std::cell::RefCell;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

use rustc_hash::FxHashSet;

use crate::chipdb::{NodeId, PipArc, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;

use super::cost_to_go::{CostToGo, Radius, Reach, ReverseSearch};
use super::forward_field::ForwardField;
use super::sink_side::SinkSide;
use crate::router::search::astar::{AStarExit, PathCost, PathCostModel};
use crate::router::search::visits::Visits;

#[derive(Clone, Copy)]
struct Arrival {
    node: NodeId,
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
            .then_with(|| theirs.node.cmp(&mine.node))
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

/// One forward search's path, cost and exit. `reached` lists every wire the
/// search arrived at while the profile retains reached sets, else nothing.
pub struct ForwardResult {
    pub path: Option<Vec<PipId>>,
    pub pops: usize,
    pub best_score: PathCost,
    pub exit: AStarExit,
    #[cfg(feature = "router-profile")]
    pub reached: Vec<WireId>,
    #[cfg(feature = "router-profile")]
    pub counters: super::profile::SearchCounters,
}

struct Search<'a, M> {
    ctx: &'a Context,
    model: &'a M,
    main: BinaryHeap<Ranked>,
    group: BinaryHeap<Reverse<(PathCost, NodeId)>>,
    visits: &'a mut Visits<Queue>,
    sink_side: SinkSide<'a>,
    /// Sources the reverse search has yet to settle, when a field holds them.
    waiting_sources: usize,
    #[cfg(feature = "router-profile")]
    counters: super::profile::SearchCounters,
}

impl<M: PathCostModel> Search<'_, M> {
    #[cfg_attr(not(feature = "router-profile"), allow(clippy::needless_return))]
    fn offer(&mut self, reverse: &ReverseSearch, arrival: Arrival) {
        match reverse.reach(arrival.node) {
            Reach::Settled(distance) => {
                let ranked = Ranked::new(arrival, distance);
                if ranked.estimate >= self.sink_side.estimate_limit() {
                    return;
                }
                self.main.push(ranked);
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
        #[cfg(feature = "router-profile")]
        {
            self.counters.pushes += 1;
        }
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
                .is_none_or(|ranked| bound < ranked.estimate)
    }

    fn settle_while_group_leads(&mut self, reverse: &mut ReverseSearch) {
        while self.group_leads(reverse) {
            if reverse.tighten() {
                continue;
            }
            let (node, distance) = reverse
                .settle_next()
                .expect("the group waits only while the radius is open");
            #[cfg(feature = "router-profile")]
            {
                self.counters.reverse_settled += 1;
            }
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
                    self.main.push(Ranked::new(arrival, distance));
                    #[cfg(feature = "router-profile")]
                    {
                        self.counters.group_moves += 1;
                    }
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
        self.main.push(Ranked::new(arrival, distance));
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
}

/// A* from `sources` to the sink of `cost_to_go` inside its box, under the
/// edge costs of `model`, with the reverse search directed by `field` when
/// given. Optimal because d is consistent and every arrival leaves the group
/// only once its lower bound no longer leads. Panics unless `model`'s box is
/// that of `cost_to_go`, every source is canonical and `field` holds them all.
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
            "the forward field holds every source at 0"
        );
    }
    let sink = cost_to_go.sink();
    if sources.contains(&sink) {
        return ForwardResult {
            path: Some(Vec::new()),
            pops: 0,
            best_score: 0,
            exit: AStarExit::Reached,
            #[cfg(feature = "router-profile")]
            reached: vec![sink],
            #[cfg(feature = "router-profile")]
            counters: Default::default(),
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
    let chipdb = ctx.chipdb();
    let sink = cost_to_go.sink();
    #[cfg(feature = "router-profile")]
    let field_settles = field.as_deref().map_or(0, ForwardField::settles);
    let settled_sources = field
        .as_deref()
        .map(|field| cost_to_go.settled_sources(ctx, sources, field));
    let mut reverse = cost_to_go.reverse_search(ctx, field);
    let graph = chipdb.routing_graph();
    let sink_node = graph.node(sink);
    let mut search = Search {
        ctx,
        model,
        main: BinaryHeap::new(),
        group: BinaryHeap::new(),
        visits,
        sink_side: SinkSide::new(sink_node, sink_visits),
        waiting_sources: 0,
        #[cfg(feature = "router-profile")]
        counters: super::profile::SearchCounters {
            source_estimate: PathCost::MAX,
            ..Default::default()
        },
    };
    match settled_sources {
        Some(settled) => {
            if reverse.least_key() != Radius::Exhausted {
                search.waiting_sources = sources.len() - settled.len();
            }
            for (node, distance) in settled {
                search.start(node, distance);
            }
        }
        None => {
            for &source in sources {
                assert_eq!(
                    chipdb.canonical_wire(source),
                    source,
                    "source {source:?} is a canonical wire"
                );
                let arrival = search.source_arrival(graph.node(source));
                search.record(arrival, None);
                search.offer(&reverse, arrival);
            }
        }
    }
    #[cfg(feature = "router-profile")]
    {
        let settled = search
            .main
            .iter()
            .map(|ranked| ranked.estimate - ranked.arrival.cost);
        let waiting = match reverse.least_key() {
            Radius::Open(radius) => radius,
            Radius::Exhausted => super::cost_to_go::UNREACHABLE,
        };
        search.counters.source_estimate = match settled.len() == sources.len() {
            true => settled.min().unwrap_or(PathCost::MAX),
            false => settled.min().unwrap_or(PathCost::MAX).min(waiting.into()),
        };
    }

    let mut pops = 0usize;
    loop {
        search.sink_side.settle(ctx, model, &reverse, search.visits);
        #[cfg(feature = "router-profile")]
        let settling = std::time::Instant::now();
        search.settle_while_group_leads(&mut reverse);
        #[cfg(feature = "router-profile")]
        {
            search.counters.reverse_elapsed += settling.elapsed();
        }
        let limit = search.sink_side.estimate_limit();
        let Some(Ranked { arrival, .. }) =
            search.main.pop().filter(|ranked| ranked.estimate < limit)
        else {
            break;
        };
        pops += 1;
        let visit = search
            .visits
            .get_mut(arrival.node)
            .expect("a queued arrival has a visit");
        if visit.score() < arrival.score() {
            #[cfg(feature = "router-profile")]
            {
                search.counters.stale_pops += 1;
            }
            continue;
        }
        if visit.expanded || search.sink_side.has_settled(arrival.node) {
            continue;
        }
        visit.expanded = true;
        #[cfg(feature = "router-profile")]
        {
            search.counters.expanded += 1;
        }
        search.expand(&reverse, arrival);
    }
    let reached = search.sink_side.meeting().map(|node| {
        let ahead = search
            .visits
            .get(node)
            .expect("both searches reached the meeting node");
        let behind = search.sink_side.arrival(node);
        Arrival {
            node,
            cost: ahead.cost + behind.cost,
            penalty: ahead.penalty + behind.penalty,
        }
    });
    let path = reached.map(|Arrival { node, .. }| {
        let mut pips = search.visits.path_to(node);
        pips.extend(search.sink_side.path_from(node));
        pips
    });
    #[cfg(feature = "router-profile")]
    {
        search.counters.reverse_promoted = reverse.promoted();
        search.counters.field_settled = u32::try_from(reverse.field_settles() - field_settles)
            .expect("one search settles fewer than 2^32 field nodes");
    }
    #[cfg(feature = "router-profile")]
    let closing = std::time::Instant::now();
    reverse.close();
    #[cfg(feature = "router-profile")]
    {
        search.counters.reverse_elapsed += closing.elapsed();
        search.counters.rerun_cap = search
            .counters
            .source_estimate
            .min(PathCost::from(cost_to_go.unsettled_bound()));
        if let Some(arrival) = reached {
            search.counters.reached_cost = arrival.cost;
            search.counters.reached_penalty = arrival.penalty;
        }
    }

    ForwardResult {
        path,
        pops,
        best_score: reached.map_or(PathCost::MAX, Arrival::score),
        exit: match reached {
            Some(_) => AStarExit::Reached,
            None => AStarExit::HeapDrained,
        },
        #[cfg(feature = "router-profile")]
        reached: match super::profile::retains_reached() {
            true => search
                .visits
                .iter()
                .map(|visit| graph.wire(visit.node))
                .collect(),
            false => Vec::new(),
        },
        #[cfg(feature = "router-profile")]
        counters: search.counters,
    }
}
