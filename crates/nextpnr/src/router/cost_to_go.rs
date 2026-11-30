//! Per-sink cost-to-go lower bound for Router2, from a reverse Dijkstra over
//! congestion-free edge costs that resumes across searches and passes
//! (Silver's Reverse Resumable A*). Frozen during one forward search,
//! `min(distance, radius)` is consistent with every Router2 edge cost.

use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::BinaryHeap;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::WireId;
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Distance {
    Tentative(DelayT),
    Settled(DelayT),
}

/// Exact congestion-free distance to `sink` of every node settled so far,
/// over pips whose tile lies in `bbox`.
pub struct CostToGo {
    sink: WireId,
    bbox: BoundingBox,
    floor_penalty: FloorPenalty,
    known: FxHashMap<WireId, Distance>,
    frontier: BinaryHeap<Reverse<(DelayT, u64)>>,
}

impl CostToGo {
    pub fn new(sink: WireId, bbox: BoundingBox, floor_penalty: FloorPenalty) -> Self {
        let mut known = FxHashMap::default();
        known.insert(sink, Distance::Tentative(0));
        let mut frontier = BinaryHeap::new();
        frontier.push(Reverse((0, sink.raw())));
        Self {
            sink,
            bbox,
            floor_penalty,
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

    /// Settle nodes until one of `sources` is settled or the box is exhausted.
    /// Returns how many nodes this call settled.
    pub fn settle_until_any(&mut self, ctx: &Context, sources: &FxHashSet<WireId>) -> usize {
        let any_settled = sources
            .iter()
            .any(|source| matches!(self.known.get(source), Some(Distance::Settled(_))));
        if any_settled {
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

    fn drop_stale_frontier_top(&mut self) {
        while let Some(&Reverse((distance, raw))) = self.frontier.peek() {
            if self.known[&WireId::from_raw(raw)] == Distance::Tentative(distance) {
                return;
            }
            self.frontier.pop();
        }
    }

    fn settle_next(&mut self, ctx: &Context) -> Option<WireId> {
        let chipdb = ctx.chipdb();
        while let Some(Reverse((distance, raw))) = self.frontier.pop() {
            let node = WireId::from_raw(raw);
            let entry = self
                .known
                .get_mut(&node)
                .expect("a frontier node has a known distance");
            if *entry != Distance::Tentative(distance) {
                continue;
            }
            *entry = Distance::Settled(distance);
            let arrival = distance + self.floor_penalty.0;
            chipdb.pips_uphill_cb(node, |pip| {
                let (x, y) = chipdb.tile_xy(pip.tile());
                if !self.bbox.contains(x, y) {
                    return;
                }
                let from = chipdb.pip_src_wire(pip);
                let through = arrival + default_pip_cost(ctx, pip);
                match self.known.entry(from) {
                    Entry::Occupied(mut known) => match *known.get() {
                        Distance::Tentative(previous) if through < previous => {
                            known.insert(Distance::Tentative(through));
                            self.frontier.push(Reverse((through, from.raw())));
                        }
                        Distance::Tentative(_) | Distance::Settled(_) => {}
                    },
                    Entry::Vacant(vacant) => {
                        vacant.insert(Distance::Tentative(through));
                        self.frontier.push(Reverse((through, from.raw())));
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
            .filter(|distance| matches!(distance, Distance::Settled(_)))
            .count();
        let live = self
            .frontier
            .iter()
            .filter(|Reverse((distance, raw))| {
                self.known[&WireId::from_raw(*raw)] == Distance::Tentative(*distance)
            })
            .count();
        Footprint {
            settled,
            tentative: self.known.len() - settled,
            map_capacity: self.known.capacity(),
            map_slot_bytes: size_of::<(WireId, Distance)>(),
            frontier_len: self.frontier.len(),
            frontier_live: live,
            frontier_capacity: self.frontier.capacity(),
            frontier_entry_bytes: size_of::<Reverse<(DelayT, u64)>>(),
        }
    }

    #[cfg(feature = "router-profile")]
    pub fn known_keys(&self) -> impl Iterator<Item = WireId> + '_ {
        self.known.keys().copied()
    }

    #[cfg(feature = "router-profile")]
    pub fn settled_keys(&self) -> impl Iterator<Item = WireId> + '_ {
        self.known
            .iter()
            .filter(|(_, distance)| matches!(distance, Distance::Settled(_)))
            .map(|(&node, _)| node)
    }

    /// Lower bound on the Router2 cost from `node` to the sink: the settled
    /// distance, else the frontier radius, else [`UNREACHABLE`].
    pub fn lower_bound(&self, node: WireId) -> DelayT {
        match self.known.get(&node) {
            Some(&Distance::Settled(distance)) => distance,
            _ => self
                .frontier
                .peek()
                .map_or(UNREACHABLE, |Reverse((radius, _))| *radius),
        }
    }
}
