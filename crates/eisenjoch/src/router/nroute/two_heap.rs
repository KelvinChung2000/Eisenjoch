//! nRoute's forward A*, with the sink's reverse cost-to-go extended only as
//! far as the search needs. Arrivals at settled nodes wait in the main heap
//! under g + d. An arrival at an unsettled node u costs at least
//! g + K - pi(u) >= K + max(0, g - cap), where K is the reverse least key, so one
//! group heap orders them by g. The reverse search settles while that bound leads.
//!
//! Every key the search keeps is a canonical wire, so its per-node state is
//! one thread-local slot per flat wire, stamped with the search's epoch. A
//! new search forgets the previous one by moving to the next epoch.

use std::cell::RefCell;
use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

use rustc_hash::FxHashSet;

use crate::chipdb::{FlatWire, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;

use super::cost_to_go::{CostToGo, Radius, Reach, ReverseSearch};
use super::forward_field::ForwardField;
use crate::router::search::astar::{AStarExit, PathCost, PathCostModel};

#[derive(Clone, Copy)]
struct Arrival {
    node: FlatWire,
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
            .then_with(|| theirs.node.cmp(&mine.node))
            .then_with(|| theirs.at.raw().cmp(&mine.at.raw()))
    }
}

/// The best arrival at one node, the pip it came through, whether the node
/// was expanded, and where an arrival waiting in the group entered it.
#[derive(Clone, Copy)]
struct Visit {
    wire: WireId,
    cost: PathCost,
    penalty: PathCost,
    parent: Option<PipId>,
    expanded: bool,
    waiting: Option<WireId>,
}

impl Visit {
    fn score(&self) -> PathCost {
        self.cost + self.penalty
    }
}

struct Visits {
    epoch: u32,
    slots: Vec<u64>,
    visits: Vec<Visit>,
}

thread_local! {
    static VISITS: RefCell<Visits> = const {
        RefCell::new(Visits {
            epoch: 0,
            slots: Vec::new(),
            visits: Vec::new(),
        })
    };
}

impl Visits {
    /// Forget every visit and size the slots for `nodes` flat wires.
    fn begin(&mut self, nodes: usize) {
        self.visits.clear();
        if self.slots.len() != nodes {
            self.slots = vec![0; nodes];
            self.epoch = 0;
        }
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.slots.fill(0);
            self.epoch = 1;
        }
    }

    #[inline]
    fn index(&self, node: FlatWire) -> Option<usize> {
        let stamped = self.slots[node.index()];
        ((stamped >> 32) as u32 == self.epoch).then_some(stamped as u32 as usize)
    }

    #[inline]
    fn get(&self, node: FlatWire) -> Option<&Visit> {
        self.index(node).map(|index| &self.visits[index])
    }

    #[inline]
    fn get_mut(&mut self, node: FlatWire) -> Option<&mut Visit> {
        self.index(node).map(|index| &mut self.visits[index])
    }

    /// Set the best arrival at `node`, keeping its expanded and waiting state.
    #[inline]
    fn record(
        &mut self,
        node: FlatWire,
        wire: WireId,
        arrival: Arrival,
        parent: Option<PipId>,
    ) -> &mut Visit {
        let index = match self.index(node) {
            Some(index) => index,
            None => {
                let index = self.visits.len();
                self.slots[node.index()] = (u64::from(self.epoch) << 32)
                    | u64::from(
                        u32::try_from(index).expect("a search visits fewer than 2^32 nodes"),
                    );
                self.visits.push(Visit {
                    wire,
                    cost: 0,
                    penalty: 0,
                    parent: None,
                    expanded: false,
                    waiting: None,
                });
                index
            }
        };
        let visit = &mut self.visits[index];
        visit.cost = arrival.cost;
        visit.penalty = arrival.penalty;
        visit.parent = parent;
        visit
    }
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
    group: BinaryHeap<Reverse<(PathCost, FlatWire)>>,
    visits: &'a mut Visits,
    #[cfg(feature = "router-profile")]
    counters: super::profile::SearchCounters,
}

impl<M: PathCostModel> Search<'_, M> {
    #[cfg_attr(not(feature = "router-profile"), allow(clippy::needless_return))]
    fn offer(&mut self, reverse: &ReverseSearch, arrival: Arrival) {
        match reverse.reach(arrival.node) {
            Reach::Settled(distance) => self.main.push(Ranked::new(arrival, distance)),
            Reach::BeyondRadius => {
                self.group.push(Reverse((arrival.score(), arrival.node)));
                self.visits
                    .get_mut(arrival.node)
                    .expect("an offered arrival has a visit")
                    .waiting = Some(arrival.at);
            }
            Reach::Unreachable => return,
        }
        #[cfg(feature = "router-profile")]
        {
            self.counters.pushes += 1;
        }
    }

    /// The least g of an arrival still waiting in the group, dropping
    /// entries a later arrival or a settle has replaced.
    fn least_waiting_score(&mut self) -> Option<PathCost> {
        while let Some(&Reverse((score, node))) = self.group.peek() {
            let visit = self.visits.get(node).expect("a group entry has a visit");
            if visit.waiting.is_some() && visit.score() == score {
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
        self.main
            .peek()
            .is_none_or(|ranked| bound < ranked.estimate)
    }

    fn settle_while_group_leads(&mut self, reverse: &mut ReverseSearch) {
        while self.group_leads(reverse) {
            let (node, distance) = reverse
                .settle_next()
                .expect("the group waits only while the radius is open");
            #[cfg(feature = "router-profile")]
            {
                self.counters.reverse_settled += 1;
            }
            if let Some(visit) = self.visits.get_mut(node) {
                if let Some(at) = visit.waiting.take() {
                    let arrival = Arrival {
                        node,
                        at,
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
                for Reverse((_, node)) in self.group.drain() {
                    self.visits
                        .get_mut(node)
                        .expect("a group entry has a visit")
                        .waiting = None;
                }
            }
        }
    }

    fn expand(&mut self, reverse: &ReverseSearch, from: Arrival, from_wire: WireId) {
        let ctx = self.ctx;
        let chipdb = ctx.chipdb();
        let bbox = *reverse.bbox();
        chipdb.pips_downhill_cb(from_wire, |pip| {
            let (x, y) = chipdb.tile_xy(pip.tile());
            if !bbox.contains(x, y) || !ctx.check_pip_avail(pip) {
                return;
            }
            let at = chipdb.pip_dst_tile_wire(pip);
            let next = chipdb.canonical_wire(at);
            if self.model.is_blocked(ctx, next) {
                return;
            }
            let arrival = Arrival {
                node: reverse.node(next),
                at,
                cost: from.cost + PathCost::from(self.model.pip_cost(ctx, pip)),
                penalty: from.penalty + PathCost::from(self.model.wire_penalty(ctx, next)),
            };
            if self
                .visits
                .get(arrival.node)
                .is_some_and(|visit| visit.score() <= arrival.score())
            {
                return;
            }
            self.visits.record(arrival.node, next, arrival, Some(pip));
            self.offer(reverse, arrival);
        });
    }

    /// The pips from a source to `sink`, following each visit's parent.
    fn path_to(&self, reverse: &ReverseSearch, sink: FlatWire) -> Vec<PipId> {
        let chipdb = self.ctx.chipdb();
        let mut pips = Vec::new();
        let mut node = sink;
        while let Some(pip) = self
            .visits
            .get(node)
            .expect("every node on a reached path has a visit")
            .parent
        {
            pips.push(pip);
            node = reverse.node(chipdb.pip_src_wire(pip));
        }
        pips.reverse();
        pips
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
    assert_eq!(
        model.bboxes(),
        std::slice::from_ref(cost_to_go.bbox()),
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
    VISITS.with_borrow_mut(|visits| {
        visits.begin(ctx.chipdb().flat_wires().len());
        search(ctx, model, sources, cost_to_go, field, visits)
    })
}

fn search<M: PathCostModel>(
    ctx: &Context,
    model: &M,
    sources: &FxHashSet<WireId>,
    cost_to_go: &mut CostToGo,
    field: Option<&mut ForwardField>,
    visits: &mut Visits,
) -> ForwardResult {
    let chipdb = ctx.chipdb();
    let sink = cost_to_go.sink();
    #[cfg(feature = "router-profile")]
    let field_settles = field.as_deref().map_or(0, ForwardField::settles);
    let mut reverse = cost_to_go.reverse_search(ctx, field);
    let sink_node = reverse.node(sink);
    let mut search = Search {
        ctx,
        model,
        main: BinaryHeap::new(),
        group: BinaryHeap::new(),
        visits,
        #[cfg(feature = "router-profile")]
        counters: super::profile::SearchCounters {
            source_estimate: PathCost::MAX,
            ..Default::default()
        },
    };
    for &source in sources {
        assert_eq!(
            chipdb.canonical_wire(source),
            source,
            "source {source:?} is a canonical wire"
        );
        let arrival = Arrival {
            node: reverse.node(source),
            at: source,
            cost: model.source_cost(source),
            penalty: 0,
        };
        search.visits.record(arrival.node, source, arrival, None);
        #[cfg(feature = "router-profile")]
        {
            let estimate = match (reverse.reach(arrival.node), reverse.least_key()) {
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

    let mut pops = 0usize;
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
        if arrival.node == sink_node {
            break Some(arrival);
        }
        if visit.expanded {
            continue;
        }
        visit.expanded = true;
        let wire = visit.wire;
        #[cfg(feature = "router-profile")]
        {
            search.counters.expanded += 1;
        }
        search.expand(&reverse, arrival, wire);
    };
    let path = reached.map(|_| search.path_to(&reverse, sink_node));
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
                .visits
                .iter()
                .map(|visit| visit.wire)
                .collect(),
            false => Vec::new(),
        },
        #[cfg(feature = "router-profile")]
        counters: search.counters,
    }
}
