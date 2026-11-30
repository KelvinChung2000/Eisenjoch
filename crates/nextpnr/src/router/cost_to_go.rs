//! Per-sink cost-to-go lower bound for Router2, from a reverse Dijkstra over
//! congestion-free edge costs that resumes across searches and passes
//! (Silver's Reverse Resumable A*). Frozen during one forward search,
//! `min(distance, radius)` is consistent with every Router2 edge cost.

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
    pub tentative: usize,
    pub map_capacity: usize,
    pub map_slot_bytes: usize,
    pub frontier_len: usize,
    pub frontier_live: usize,
    pub frontier_capacity: usize,
    pub frontier_entry_bytes: usize,
}

/// A non-negative distance in the low 31 bits and whether it is settled in the top bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Label(u32);

impl Label {
    const SETTLED: u32 = 1 << 31;

    fn tentative(distance: DelayT) -> Self {
        Self(u32::try_from(distance).expect("a cost-to-go distance is non-negative"))
    }

    fn settled(self) -> Self {
        Self(self.0 | Self::SETTLED)
    }

    fn is_settled(self) -> bool {
        self.0 & Self::SETTLED != 0
    }

    fn distance(self) -> DelayT {
        (self.0 & !Self::SETTLED) as DelayT
    }
}

/// `(distance, node)` packed so that integer order is the Dijkstra pop order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct FrontierEntry(u64);

impl FrontierEntry {
    fn new(label: Label, node: DenseWire) -> Self {
        Self((u64::from(label.0) << 32) | u64::from(node.raw()))
    }

    fn label(self) -> Label {
        Label((self.0 >> 32) as u32)
    }

    fn node(self) -> DenseWire {
        DenseWire::from_raw(self.0 as u32)
    }
}

/// Exact congestion-free distance to `sink` of every node settled so far,
/// over pips whose tile lies in `bbox`.
pub struct CostToGo {
    sink: WireId,
    bbox: BoundingBox,
    floor_penalty: FloorPenalty,
    dense: DenseWires,
    known: FxHashMap<DenseWire, Label>,
    frontier: BinaryHeap<Reverse<FrontierEntry>>,
}

impl CostToGo {
    pub fn new(
        ctx: &Context,
        sink: WireId,
        bbox: BoundingBox,
        floor_penalty: FloorPenalty,
    ) -> Self {
        let dense = ctx.chipdb().dense_wires();
        let start = Label::tentative(0);
        let mut known = FxHashMap::default();
        known.insert(dense.dense(sink), start);
        let mut frontier = BinaryHeap::new();
        frontier.push(Reverse(FrontierEntry::new(start, dense.dense(sink))));
        Self {
            sink,
            bbox,
            floor_penalty,
            dense,
            known,
            frontier,
        }
    }

    pub fn sink(&self) -> WireId {
        self.sink
    }

    pub fn bbox(&self) -> &BoundingBox {
        &self.bbox
    }

    /// Nodes this cost-to-go has a distance for, settled or tentative.
    pub fn known_nodes(&self) -> usize {
        self.known.len()
    }

    fn is_settled(&self, node: WireId) -> bool {
        self.known
            .get(&self.dense.dense(node))
            .is_some_and(|label| label.is_settled())
    }

    /// Settle nodes until one of `sources` is settled or the box is exhausted.
    /// Returns how many nodes this call settled.
    pub fn settle_until_any(&mut self, ctx: &Context, sources: &FxHashSet<WireId>) -> usize {
        if sources.iter().any(|&source| self.is_settled(source)) {
            return 0;
        }
        let mut settled = 0usize;
        while let Some(node) = self.settle_next(ctx) {
            settled += 1;
            if sources.contains(&node) {
                break;
            }
        }
        self.drop_stale_frontier_top();
        settled
    }

    fn is_live(&self, entry: FrontierEntry) -> bool {
        self.known[&entry.node()] == entry.label()
    }

    fn drop_stale_frontier_top(&mut self) {
        while let Some(&Reverse(entry)) = self.frontier.peek() {
            if self.is_live(entry) {
                return;
            }
            self.frontier.pop();
        }
    }

    fn settle_next(&mut self, ctx: &Context) -> Option<WireId> {
        let chipdb = ctx.chipdb();
        while let Some(Reverse(entry)) = self.frontier.pop() {
            let label = self
                .known
                .get_mut(&entry.node())
                .expect("a frontier node has a known distance");
            if *label != entry.label() {
                continue;
            }
            *label = label.settled();
            let node = self.dense.wire(entry.node());
            let arrival = entry.label().distance() + self.floor_penalty.0;
            chipdb.pips_uphill_cb(node, |pip| {
                let (x, y) = chipdb.tile_xy(pip.tile());
                if !self.bbox.contains(x, y) {
                    return;
                }
                let from = self.dense.dense(chipdb.pip_src_wire(pip));
                let through = Label::tentative(arrival + default_pip_cost(ctx, pip));
                match self.known.entry(from) {
                    Entry::Occupied(mut known) => {
                        let previous = *known.get();
                        if !previous.is_settled() && through.distance() < previous.distance() {
                            known.insert(through);
                            self.frontier
                                .push(Reverse(FrontierEntry::new(through, from)));
                        }
                    }
                    Entry::Vacant(vacant) => {
                        vacant.insert(through);
                        self.frontier
                            .push(Reverse(FrontierEntry::new(through, from)));
                    }
                }
            });
            return Some(node);
        }
        None
    }

    #[cfg(feature = "router-profile")]
    pub fn footprint(&self) -> Footprint {
        let settled = self
            .known
            .values()
            .filter(|label| label.is_settled())
            .count();
        let live = self
            .frontier
            .iter()
            .filter(|Reverse(entry)| self.is_live(*entry))
            .count();
        Footprint {
            settled,
            tentative: self.known.len() - settled,
            map_capacity: self.known.capacity(),
            map_slot_bytes: size_of::<(DenseWire, Label)>(),
            frontier_len: self.frontier.len(),
            frontier_live: live,
            frontier_capacity: self.frontier.capacity(),
            frontier_entry_bytes: size_of::<Reverse<FrontierEntry>>(),
        }
    }

    #[cfg(feature = "router-profile")]
    pub fn known_keys(&self) -> impl Iterator<Item = WireId> + '_ {
        self.known.keys().map(|&node| self.dense.wire(node))
    }

    #[cfg(feature = "router-profile")]
    pub fn settled_keys(&self) -> impl Iterator<Item = WireId> + '_ {
        self.known
            .iter()
            .filter(|(_, label)| label.is_settled())
            .map(|(&node, _)| self.dense.wire(node))
    }

    /// Lower bound on the Router2 cost from `node` to the sink: the settled
    /// distance, else the frontier radius, else [`UNREACHABLE`].
    pub fn lower_bound(&self, node: WireId) -> DelayT {
        match self.known.get(&self.dense.dense(node)) {
            Some(label) if label.is_settled() => label.distance(),
            _ => self
                .frontier
                .peek()
                .map_or(UNREACHABLE, |Reverse(entry)| entry.label().distance()),
        }
    }
}
