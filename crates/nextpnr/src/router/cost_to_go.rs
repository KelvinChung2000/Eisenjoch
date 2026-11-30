//! Per-sink cost-to-go lower bound for Router2, from a reverse Dijkstra over
//! congestion-free edge costs that resumes across searches and passes
//! (Silver's Reverse Resumable A*). Only settled distances and the frontier
//! radius persist; a resuming call rebuilds the frontier from them. Frozen
//! during one forward search, `min(distance, radius)` is consistent.

use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::BinaryHeap;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::{DenseWire, DenseWires, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;

use super::astar::default_pip_cost;

/// Heuristic value of a node from which the sink cannot be reached inside the box.
pub const UNREACHABLE: DelayT = DelayT::MAX / 4;

/// The least a Router2 edge can add on arrival at a node, whatever the congestion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FloorPenalty(DelayT);

impl FloorPenalty {
    pub fn new(penalty: DelayT) -> Self {
        assert!(penalty >= 0, "floor penalty {penalty} is non-negative");
        Self(penalty)
    }
}

#[cfg(feature = "router-profile")]
#[derive(Clone, Copy, Debug)]
pub struct Footprint {
    pub settled: usize,
    pub retained_bytes: usize,
}

/// The least tentative distance once a settle call returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Radius {
    Open(DelayT),
    Exhausted,
}

/// `(distance, node)` packed so that integer order is the Dijkstra pop order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct FrontierEntry(u64);

impl FrontierEntry {
    fn new(distance: DelayT, node: DenseWire) -> Self {
        let distance = u32::try_from(distance).expect("a cost-to-go distance is non-negative");
        Self((u64::from(distance) << 32) | u64::from(node.raw()))
    }

    fn distance(self) -> DelayT {
        (self.0 >> 32) as DelayT
    }

    fn node(self) -> DenseWire {
        DenseWire::from_raw(self.0 as u32)
    }
}

/// Settled distances in node order, searched by bisection.
#[derive(Default)]
struct SettledNodes {
    nodes: Box<[DenseWire]>,
    distances: Box<[DelayT]>,
}

impl SettledNodes {
    fn get(&self, node: DenseWire) -> Option<DelayT> {
        self.nodes
            .binary_search(&node)
            .ok()
            .map(|index| self.distances[index])
    }

    fn iter(&self) -> impl Iterator<Item = (DenseWire, DelayT)> + '_ {
        self.nodes
            .iter()
            .copied()
            .zip(self.distances.iter().copied())
    }

    fn from_unsorted(mut settled: Vec<(DenseWire, DelayT)>) -> Self {
        settled.sort_unstable_by_key(|&(node, _)| node);
        let (nodes, distances): (Vec<DenseWire>, Vec<DelayT>) = settled.into_iter().unzip();
        Self {
            nodes: nodes.into_boxed_slice(),
            distances: distances.into_boxed_slice(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Label {
    Tentative(DelayT),
    Settled(DelayT),
}

/// Every label of one settle call and its heap, rebuilt from the settled set.
#[derive(Default)]
struct Frontier {
    labels: FxHashMap<DenseWire, Label>,
    heap: BinaryHeap<Reverse<FrontierEntry>>,
}

impl Frontier {
    fn offer(&mut self, node: DenseWire, distance: DelayT) {
        match self.labels.entry(node) {
            Entry::Occupied(mut known) => match *known.get() {
                Label::Tentative(previous) if distance < previous => {
                    known.insert(Label::Tentative(distance));
                }
                Label::Tentative(_) | Label::Settled(_) => return,
            },
            Entry::Vacant(vacant) => {
                vacant.insert(Label::Tentative(distance));
            }
        }
        self.heap.push(Reverse(FrontierEntry::new(distance, node)));
    }

    fn is_live(&self, entry: FrontierEntry) -> bool {
        self.labels.get(&entry.node()) == Some(&Label::Tentative(entry.distance()))
    }

    fn settle_next(&mut self) -> Option<FrontierEntry> {
        while let Some(Reverse(entry)) = self.heap.pop() {
            if self.is_live(entry) {
                self.labels
                    .insert(entry.node(), Label::Settled(entry.distance()));
                return Some(entry);
            }
        }
        None
    }

    fn radius(&mut self) -> Radius {
        while let Some(&Reverse(entry)) = self.heap.peek() {
            if self.is_live(entry) {
                return Radius::Open(entry.distance());
            }
            self.heap.pop();
        }
        Radius::Exhausted
    }

    fn into_settled(self) -> SettledNodes {
        SettledNodes::from_unsorted(
            self.labels
                .into_iter()
                .filter_map(|(node, label)| match label {
                    Label::Settled(distance) => Some((node, distance)),
                    Label::Tentative(_) => None,
                })
                .collect(),
        )
    }
}

/// Exact congestion-free distance to `sink` of every node settled so far,
/// over pips whose tile lies in `bbox`.
pub struct CostToGo {
    sink: WireId,
    bbox: BoundingBox,
    floor_penalty: FloorPenalty,
    dense: DenseWires,
    settled: SettledNodes,
    radius: Radius,
}

impl CostToGo {
    pub fn new(
        ctx: &Context,
        sink: WireId,
        bbox: BoundingBox,
        floor_penalty: FloorPenalty,
    ) -> Self {
        Self {
            sink,
            bbox,
            floor_penalty,
            dense: ctx.chipdb().dense_wires(),
            settled: SettledNodes::default(),
            radius: Radius::Open(0),
        }
    }

    pub fn sink(&self) -> WireId {
        self.sink
    }

    pub fn bbox(&self) -> &BoundingBox {
        &self.bbox
    }

    /// Nodes this cost-to-go has an exact distance for.
    pub fn settled_nodes(&self) -> usize {
        self.settled.nodes.len()
    }

    /// Settle nodes until one of `sources` is settled or the box is exhausted.
    /// Returns how many nodes this call settled.
    pub fn settle_until_any(&mut self, ctx: &Context, sources: &FxHashSet<WireId>) -> usize {
        let any_settled = sources
            .iter()
            .any(|&source| self.settled.get(self.dense.dense(source)).is_some());
        if any_settled || self.radius == Radius::Exhausted {
            return 0;
        }
        let mut frontier = self.rebuild_frontier(ctx);
        let mut settled = 0usize;
        while let Some(entry) = frontier.settle_next() {
            settled += 1;
            self.relax_uphill(ctx, entry, &mut frontier);
            if sources.contains(&self.dense.wire(entry.node())) {
                break;
            }
        }
        self.radius = frontier.radius();
        self.settled = frontier.into_settled();
        settled
    }

    fn rebuild_frontier(&self, ctx: &Context) -> Frontier {
        let mut frontier = Frontier::default();
        frontier.labels.reserve(self.settled.nodes.len());
        frontier.labels.extend(
            self.settled
                .iter()
                .map(|(node, distance)| (node, Label::Settled(distance))),
        );
        frontier.offer(self.dense.dense(self.sink), 0);
        for (node, distance) in self.settled.iter() {
            self.relax_uphill(ctx, FrontierEntry::new(distance, node), &mut frontier);
        }
        frontier
    }

    fn relax_uphill(&self, ctx: &Context, settled: FrontierEntry, frontier: &mut Frontier) {
        let chipdb = ctx.chipdb();
        let arrival = settled.distance() + self.floor_penalty.0;
        chipdb.pips_uphill_cb(self.dense.wire(settled.node()), |pip| {
            let (x, y) = chipdb.tile_xy(pip.tile());
            if !self.bbox.contains(x, y) {
                return;
            }
            let from = self.dense.dense(chipdb.pip_src_wire(pip));
            frontier.offer(from, arrival + default_pip_cost(ctx, pip));
        });
    }

    #[cfg(feature = "router-profile")]
    pub fn footprint(&self) -> Footprint {
        Footprint {
            settled: self.settled.nodes.len(),
            retained_bytes: size_of_val(&*self.settled.nodes)
                + size_of_val(&*self.settled.distances),
        }
    }

    #[cfg(feature = "router-profile")]
    pub fn settled_keys(&self) -> impl Iterator<Item = WireId> + '_ {
        self.settled.nodes.iter().map(|&node| self.dense.wire(node))
    }

    /// Lower bound on the Router2 cost from `node` to the sink: the settled
    /// distance, else the frontier radius, else [`UNREACHABLE`].
    pub fn lower_bound(&self, node: WireId) -> DelayT {
        match (self.settled.get(self.dense.dense(node)), self.radius) {
            (Some(distance), _) => distance,
            (None, Radius::Open(radius)) => radius,
            (None, Radius::Exhausted) => UNREACHABLE,
        }
    }
}
