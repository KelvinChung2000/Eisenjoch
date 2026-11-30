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
    pub tiles: usize,
    pub max_distance: DelayT,
}

/// The least tentative distance once a settle call returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Radius {
    Open(DelayT),
    Exhausted,
}

/// How far past the nearest source distance an upper bound may push one
/// settle call, as a multiple of that distance.
const REACH_PER_NEAREST_SOURCE: DelayT = 3;

impl Radius {
    fn exceeds_target(self, nearest_source: Option<DelayT>, upper_bound: Option<DelayT>) -> bool {
        match (self, nearest_source) {
            (Self::Exhausted, _) => true,
            (Self::Open(_), None) => false,
            (Self::Open(radius), Some(nearest)) => {
                let reach = nearest.saturating_mul(REACH_PER_NEAREST_SOURCE);
                radius > nearest.max(upper_bound.map_or(nearest, |bound| bound.min(reach)))
            }
        }
    }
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

/// Distances of one sink in 16 bits when the largest fits, else in 32.
enum Distances {
    Narrow(Box<[u16]>),
    Wide(Box<[DelayT]>),
}

impl Default for Distances {
    fn default() -> Self {
        Self::Narrow(Box::default())
    }
}

impl Distances {
    fn new(distances: Vec<DelayT>) -> Self {
        let narrow: Result<Box<[u16]>, _> = distances
            .iter()
            .map(|&distance| u16::try_from(distance))
            .collect();
        match narrow {
            Ok(narrow) => Self::Narrow(narrow),
            Err(_) => Self::Wide(distances.into_boxed_slice()),
        }
    }

    fn get(&self, index: usize) -> DelayT {
        match self {
            Self::Narrow(distances) => DelayT::from(distances[index]),
            Self::Wide(distances) => distances[index],
        }
    }
}

/// Settled distances in node order. Nodes that share their top 16 bits form
/// one group, so an entry keeps only its low 16 bits; both levels bisect.
#[derive(Default)]
struct SettledNodes {
    group_highs: Box<[u16]>,
    group_ends: Box<[u32]>,
    lows: Box<[u16]>,
    distances: Distances,
}

fn split(node: DenseWire) -> (u16, u16) {
    ((node.raw() >> 16) as u16, node.raw() as u16)
}

fn join(high: u16, low: u16) -> DenseWire {
    DenseWire::from_raw((u32::from(high) << 16) | u32::from(low))
}

impl SettledNodes {
    fn len(&self) -> usize {
        self.lows.len()
    }

    fn group(&self, group: usize) -> std::ops::Range<usize> {
        let start = group
            .checked_sub(1)
            .map_or(0, |previous| self.group_ends[previous]);
        start as usize..self.group_ends[group] as usize
    }

    fn get(&self, node: DenseWire) -> Option<DelayT> {
        let (high, low) = split(node);
        let group = self.group(self.group_highs.binary_search(&high).ok()?);
        let offset = self.lows[group.clone()].binary_search(&low).ok()?;
        Some(self.distances.get(group.start + offset))
    }

    fn iter(&self) -> impl Iterator<Item = (DenseWire, DelayT)> + '_ {
        self.group_highs
            .iter()
            .enumerate()
            .flat_map(move |(group, &high)| {
                self.group(group)
                    .map(move |index| (join(high, self.lows[index]), self.distances.get(index)))
            })
    }

    fn from_unsorted(mut settled: Vec<(DenseWire, DelayT)>) -> Self {
        settled.sort_unstable_by_key(|&(node, _)| node);
        let mut group_highs = Vec::new();
        let mut group_ends = Vec::new();
        let mut end = 0u32;
        for group in settled.chunk_by(|&(a, _), &(b, _)| split(a).0 == split(b).0) {
            end += u32::try_from(group.len()).expect("a sink settles fewer than 2^32 nodes");
            group_highs.push(split(group[0].0).0);
            group_ends.push(end);
        }
        Self {
            group_highs: group_highs.into_boxed_slice(),
            group_ends: group_ends.into_boxed_slice(),
            lows: settled.iter().map(|&(node, _)| split(node).1).collect(),
            distances: Distances::new(settled.into_iter().map(|(_, distance)| distance).collect()),
        }
    }

    #[cfg(feature = "router-profile")]
    fn retained_bytes(&self) -> usize {
        let distances = match &self.distances {
            Distances::Narrow(distances) => size_of_val(&**distances),
            Distances::Wide(distances) => size_of_val(&**distances),
        };
        size_of_val(&*self.group_highs)
            + size_of_val(&*self.group_ends)
            + size_of_val(&*self.lows)
            + distances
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
        self.settled.len()
    }

    /// Settle nodes until one of `sources` is settled and the radius exceeds
    /// both its distance and `upper_bound`, or the box is exhausted. Returns
    /// how many nodes this call settled.
    pub fn settle_beyond(
        &mut self,
        ctx: &Context,
        sources: &FxHashSet<WireId>,
        upper_bound: Option<DelayT>,
    ) -> usize {
        let mut nearest = sources
            .iter()
            .filter_map(|&source| self.settled.get(self.dense.dense(source)))
            .min();
        if self.radius.exceeds_target(nearest, upper_bound) {
            return 0;
        }
        let mut frontier = self.rebuild_frontier(ctx);
        let mut settled = 0usize;
        while !frontier.radius().exceeds_target(nearest, upper_bound) {
            let entry = frontier
                .settle_next()
                .expect("an open radius belongs to a live frontier entry");
            settled += 1;
            self.relax_uphill(ctx, entry, &mut frontier);
            if nearest.is_none() && sources.contains(&self.dense.wire(entry.node())) {
                nearest = Some(entry.distance());
            }
        }
        self.radius = frontier.radius();
        self.settled = frontier.into_settled();
        settled
    }

    fn rebuild_frontier(&self, ctx: &Context) -> Frontier {
        let mut frontier = Frontier::default();
        frontier.labels.reserve(self.settled.len());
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
            settled: self.settled.len(),
            retained_bytes: self.settled.retained_bytes(),
            tiles: self
                .settled
                .iter()
                .collect::<Vec<_>>()
                .chunk_by(|&(a, _), &(b, _)| self.dense.wire(a).tile() == self.dense.wire(b).tile())
                .count(),
            max_distance: self
                .settled
                .iter()
                .map(|(_, distance)| distance)
                .max()
                .unwrap_or(0),
        }
    }

    #[cfg(feature = "router-profile")]
    pub fn settled_keys(&self) -> impl Iterator<Item = WireId> + '_ {
        self.settled.iter().map(|(node, _)| self.dense.wire(node))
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
