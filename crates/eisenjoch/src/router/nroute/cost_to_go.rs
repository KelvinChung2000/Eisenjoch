//! Per-sink cost-to-go lower bound for nRoute, from a reverse Dijkstra over
//! congestion-free edge costs that resumes across searches and passes
//! (Silver's Reverse Resumable A*). Between searches the settled distances,
//! the boundary of tentative labels and the radius persist; a
//! [`ReverseSearch`] loads the boundary on its first settle and folds the
//! settled and tentative labels back when it closes.

use std::cmp::Reverse;
use std::collections::hash_map::Entry;
use std::collections::BinaryHeap;

use rustc_hash::FxHashMap;

use crate::chipdb::{DenseWire, DenseWires, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;

use crate::router::search::astar::default_pip_cost;

/// Heuristic value of a node from which the sink cannot be reached inside the box.
pub const UNREACHABLE: DelayT = DelayT::MAX / 4;

/// The least an nRoute edge can add on arrival at a node, whatever the congestion.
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
    pub boundary: usize,
    pub retained_bytes: usize,
    pub tiles: usize,
    pub max_distance: DelayT,
}

/// The least tentative distance of the reverse search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Radius {
    Open(DelayT),
    Exhausted,
}

/// What the reverse search knows of one node's cost-to-go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Settled(DelayT),
    BeyondRadius,
    Unreachable,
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
    fn is_narrow(&self) -> bool {
        matches!(self, Self::Narrow(_))
    }

    fn get(&self, index: usize) -> DelayT {
        match self {
            Self::Narrow(distances) => DelayT::from(distances[index]),
            Self::Wide(distances) => distances[index],
        }
    }
}

enum DistancesBuilder {
    Narrow(Vec<u16>),
    Wide(Vec<DelayT>),
}

impl DistancesBuilder {
    fn with_capacity(capacity: usize, narrow: bool) -> Self {
        match narrow {
            true => Self::Narrow(Vec::with_capacity(capacity)),
            false => Self::Wide(Vec::with_capacity(capacity)),
        }
    }

    fn push(&mut self, distance: DelayT) {
        match self {
            Self::Narrow(distances) => distances
                .push(u16::try_from(distance).expect("a narrow store holds only 16-bit distances")),
            Self::Wide(distances) => distances.push(distance),
        }
    }

    fn build(self) -> Distances {
        match self {
            Self::Narrow(distances) => Distances::Narrow(distances.into_boxed_slice()),
            Self::Wide(distances) => Distances::Wide(distances.into_boxed_slice()),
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

    /// This store with `fresh` merged in, every array allocated at its final
    /// length. Panics if `fresh` holds a node already stored.
    fn merged(&self, mut fresh: Vec<(DenseWire, DelayT)>) -> Self {
        fresh.sort_unstable_by_key(|&(node, _)| node);
        let len = self.len() + fresh.len();
        let narrow = self.distances.is_narrow()
            && fresh
                .iter()
                .all(|&(_, distance)| u16::try_from(distance).is_ok());
        let mut group_highs: Vec<u16> = Vec::new();
        let mut group_ends = Vec::new();
        let mut lows = Vec::with_capacity(len);
        let mut distances = DistancesBuilder::with_capacity(len, narrow);
        let end_of = |lows: &Vec<u16>| {
            u32::try_from(lows.len()).expect("a sink settles fewer than 2^32 nodes")
        };
        let mut stored = self.iter().peekable();
        let mut fresh = fresh.into_iter().peekable();
        while let Some((node, distance)) = match (stored.peek(), fresh.peek()) {
            (Some(&(old, _)), Some(&(new, _))) => {
                assert_ne!(old, new, "a node settles once per sink");
                match old < new {
                    true => stored.next(),
                    false => fresh.next(),
                }
            }
            (Some(_), None) => stored.next(),
            (None, _) => fresh.next(),
        } {
            let (high, low) = split(node);
            if group_highs.last() != Some(&high) {
                if !group_highs.is_empty() {
                    group_ends.push(end_of(&lows));
                }
                group_highs.push(high);
            }
            lows.push(low);
            distances.push(distance);
        }
        if !group_highs.is_empty() {
            group_ends.push(end_of(&lows));
        }
        Self {
            group_highs: group_highs.into_boxed_slice(),
            group_ends: group_ends.into_boxed_slice(),
            lows: lows.into_boxed_slice(),
            distances: distances.build(),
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

/// The boundary and every label settled since it was loaded, with their heap.
struct Frontier {
    labels: FxHashMap<DenseWire, Label>,
    heap: BinaryHeap<Reverse<FrontierEntry>>,
}

impl Frontier {
    fn load(boundary: &[FrontierEntry]) -> Self {
        Self {
            labels: boundary
                .iter()
                .map(|entry| (entry.node(), Label::Tentative(entry.distance())))
                .collect(),
            heap: boundary.iter().copied().map(Reverse).collect(),
        }
    }

    fn offer(&mut self, node: DenseWire, distance: DelayT, folded: &SettledNodes) {
        match self.labels.entry(node) {
            Entry::Occupied(mut known) => match *known.get() {
                Label::Tentative(previous) if distance < previous => {
                    known.insert(Label::Tentative(distance));
                }
                Label::Tentative(_) | Label::Settled(_) => return,
            },
            Entry::Vacant(vacant) => {
                if folded.get(node).is_some() {
                    return;
                }
                vacant.insert(Label::Tentative(distance));
            }
        }
        self.heap.push(Reverse(FrontierEntry::new(distance, node)));
    }

    fn settled(&self, node: DenseWire, folded: &SettledNodes) -> Option<DelayT> {
        match self.labels.get(&node) {
            Some(&Label::Settled(distance)) => Some(distance),
            Some(Label::Tentative(_)) => None,
            None => folded.get(node),
        }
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

    fn fold(self, folded: &SettledNodes) -> (SettledNodes, Box<[FrontierEntry]>) {
        let settles = self
            .labels
            .values()
            .filter(|label| matches!(label, Label::Settled(_)))
            .count();
        let mut fresh = Vec::with_capacity(settles);
        let mut boundary = Vec::with_capacity(self.labels.len() - settles);
        for (node, label) in self.labels {
            match label {
                Label::Settled(distance) => fresh.push((node, distance)),
                Label::Tentative(distance) => boundary.push(FrontierEntry::new(distance, node)),
            }
        }
        (folded.merged(fresh), boundary.into_boxed_slice())
    }
}

fn least_distance(boundary: &[FrontierEntry]) -> Radius {
    boundary
        .iter()
        .min()
        .map_or(Radius::Exhausted, |entry| Radius::Open(entry.distance()))
}

/// Exact congestion-free distance to `sink` of every node settled so far,
/// over pips whose tile lies in `bbox`.
pub struct CostToGo {
    sink: WireId,
    bbox: BoundingBox,
    floor_penalty: FloorPenalty,
    dense: DenseWires,
    settled: SettledNodes,
    boundary: Box<[FrontierEntry]>,
    radius: Radius,
}

impl CostToGo {
    pub fn new(
        ctx: &Context,
        sink: WireId,
        bbox: BoundingBox,
        floor_penalty: FloorPenalty,
    ) -> Self {
        let dense = ctx.chipdb().dense_wires();
        Self {
            sink,
            bbox,
            floor_penalty,
            settled: SettledNodes::default(),
            boundary: Box::new([FrontierEntry::new(0, dense.dense(sink))]),
            radius: Radius::Open(0),
            dense,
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

    /// Open the reverse search for one forward search. The boundary is not
    /// loaded until the first [`ReverseSearch::settle_next`].
    pub fn reverse_search(&mut self) -> ReverseSearch<'_> {
        let radius = self.radius;
        ReverseSearch {
            cost_to_go: self,
            frontier: None,
            radius,
        }
    }

    fn load_frontier(&self) -> Frontier {
        assert_eq!(
            least_distance(&self.boundary),
            self.radius,
            "the radius is the least boundary distance"
        );
        Frontier::load(&self.boundary)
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
            frontier.offer(from, arrival + default_pip_cost(ctx, pip), &self.settled);
        });
    }

    #[cfg(feature = "router-profile")]
    pub fn footprint(&self) -> Footprint {
        Footprint {
            settled: self.settled.len(),
            boundary: self.boundary.len(),
            retained_bytes: self.settled.retained_bytes() + size_of_val(&*self.boundary),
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

    /// Lower bound on the nRoute cost from `node` to the sink: the settled
    /// distance, else the frontier radius, else [`UNREACHABLE`].
    pub fn lower_bound(&self, node: WireId) -> DelayT {
        match (self.settled.get(self.dense.dense(node)), self.radius) {
            (Some(distance), _) => distance,
            (None, Radius::Open(radius)) => radius,
            (None, Radius::Exhausted) => UNREACHABLE,
        }
    }
}

/// The reverse search of one [`CostToGo`], live for one forward search.
pub struct ReverseSearch<'a> {
    cost_to_go: &'a mut CostToGo,
    frontier: Option<Frontier>,
    radius: Radius,
}

impl ReverseSearch<'_> {
    pub fn bbox(&self) -> &BoundingBox {
        &self.cost_to_go.bbox
    }

    pub fn radius(&self) -> Radius {
        self.radius
    }

    /// The reverse-search node of `canonical`, a canonical wire.
    pub fn node(&self, canonical: WireId) -> DenseWire {
        self.cost_to_go.dense.dense(canonical)
    }

    pub fn reach(&self, node: DenseWire) -> Reach {
        let folded = &self.cost_to_go.settled;
        let settled = match &self.frontier {
            Some(frontier) => frontier.settled(node, folded),
            None => folded.get(node),
        };
        match (settled, self.radius) {
            (Some(distance), _) => Reach::Settled(distance),
            (None, Radius::Open(_)) => Reach::BeyondRadius,
            (None, Radius::Exhausted) => Reach::Unreachable,
        }
    }

    /// Settle the nearest tentative node and return it with its distance,
    /// or `None` once the box is exhausted.
    pub fn settle_next(&mut self, ctx: &Context) -> Option<(DenseWire, DelayT)> {
        if self.radius == Radius::Exhausted {
            return None;
        }
        let cost_to_go = &*self.cost_to_go;
        let frontier = self
            .frontier
            .get_or_insert_with(|| cost_to_go.load_frontier());
        let entry = frontier
            .settle_next()
            .expect("an open radius belongs to a live frontier entry");
        cost_to_go.relax_uphill(ctx, entry, frontier);
        self.radius = frontier.radius();
        Some((entry.node(), entry.distance()))
    }

    /// Fold what this search settled into the compact store and keep its
    /// tentative labels as the boundary.
    pub fn close(self) {
        if let Some(frontier) = self.frontier {
            let (settled, boundary) = frontier.fold(&self.cost_to_go.settled);
            self.cost_to_go.radius = self.radius;
            self.cost_to_go.settled = settled;
            self.cost_to_go.boundary = boundary;
        }
    }
}
