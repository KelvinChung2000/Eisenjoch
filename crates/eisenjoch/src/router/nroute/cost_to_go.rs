//! Per-sink cost-to-go lower bound for nRoute, from a reverse Dijkstra over
//! congestion-free edge costs that resumes across searches and passes
//! (Silver's Reverse Resumable A*). Between searches the settled distances,
//! the boundary of tentative labels and the radius persist; a
//! [`ReverseSearch`] loads the boundary on its first settle and folds the
//! settled and tentative labels back when it closes.

use std::cell::RefCell;

use crate::chipdb::{FlatWire, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;

use super::reverse_arcs::ReverseArcs;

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
    fn new(distance: DelayT, node: FlatWire) -> Self {
        let distance = u32::try_from(distance).expect("a cost-to-go distance is non-negative");
        Self((u64::from(distance) << 32) | u64::from(node.raw()))
    }

    fn distance(self) -> DelayT {
        (self.0 >> 32) as DelayT
    }

    fn node(self) -> FlatWire {
        FlatWire::from_raw(self.0 as u32)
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

fn split(node: FlatWire) -> (u16, u16) {
    ((node.raw() >> 16) as u16, node.raw() as u16)
}

fn join(high: u16, low: u16) -> FlatWire {
    FlatWire::from_raw((u32::from(high) << 16) | u32::from(low))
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

    fn get(&self, node: FlatWire) -> Option<DelayT> {
        let (high, low) = split(node);
        let group = self.group(self.group_highs.binary_search(&high).ok()?);
        let offset = self.lows[group.clone()].binary_search(&low).ok()?;
        Some(self.distances.get(group.start + offset))
    }

    fn iter(&self) -> impl Iterator<Item = (FlatWire, DelayT)> + '_ {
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
    fn merged(&self, fresh: &mut [(FlatWire, DelayT)]) -> Self {
        radsort::sort_by_key(fresh, |&(node, _)| node.raw());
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
        let mut fresh = fresh.iter().copied().peekable();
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

impl Label {
    fn pack(self) -> u32 {
        let (distance, settled) = match self {
            Self::Tentative(distance) => (distance, 0),
            Self::Settled(distance) => (distance, 1),
        };
        let distance = u32::try_from(distance).expect("a cost-to-go distance is non-negative");
        (distance << 1) | settled
    }

    fn unpack(packed: u32) -> Self {
        let distance = (packed >> 1) as DelayT;
        match packed & 1 {
            0 => Self::Tentative(distance),
            _ => Self::Settled(distance),
        }
    }
}

/// One label slot per tile wire, each stamped with the epoch that wrote it,
/// so a new search forgets every label by moving to the next epoch.
struct Labels {
    epoch: u32,
    stamped: Box<[u64]>,
}

impl Labels {
    fn new(nodes: usize) -> Self {
        Self {
            epoch: 0,
            stamped: vec![0; nodes].into_boxed_slice(),
        }
    }

    fn begin(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.stamped.fill(0);
            self.epoch = 1;
        }
    }

    #[inline]
    fn get(&self, node: FlatWire) -> Option<Label> {
        let stamped = self.stamped[node.index()];
        ((stamped >> 32) as u32 == self.epoch).then(|| Label::unpack(stamped as u32))
    }

    #[inline]
    fn set(&mut self, node: FlatWire, label: Label) {
        self.stamped[node.index()] = (u64::from(self.epoch) << 32) | u64::from(label.pack());
    }
}

/// Dial's bucket queue on a ring wider than any arc. A bucket is sorted by
/// node when it becomes the head, which no later push can enter because every
/// arc costs at least 1, so pops follow [`FrontierEntry`] order.
struct Buckets {
    ring: Box<[Vec<FlatWire>]>,
    least: DelayT,
    head_sorted: bool,
    head_popped: usize,
    queued: usize,
}

impl Buckets {
    fn new(span: usize) -> Self {
        Self {
            ring: (0..span).map(|_| Vec::new()).collect(),
            least: 0,
            head_sorted: false,
            head_popped: 0,
            queued: 0,
        }
    }

    fn span(&self) -> usize {
        self.ring.len()
    }

    fn reset(&mut self, least: DelayT) {
        self.ring.iter_mut().for_each(Vec::clear);
        self.least = least;
        self.head_sorted = false;
        self.head_popped = 0;
        self.queued = 0;
    }

    #[inline]
    fn slot(&self, distance: DelayT) -> usize {
        distance as usize % self.ring.len()
    }

    #[inline]
    fn push(&mut self, node: FlatWire, distance: DelayT) {
        assert!(
            distance > self.least || (distance == self.least && !self.head_sorted),
            "distance {distance} joins the queue at or after its head {}",
            self.least
        );
        assert!(
            ((distance - self.least) as usize) < self.ring.len(),
            "distance {distance} lies within the ring from {}",
            self.least
        );
        let slot = self.slot(distance);
        self.ring[slot].push(node);
        self.queued += 1;
    }

    /// The least live entry, dropping stale ones on the way.
    fn head(&mut self, labels: &Labels) -> Option<FrontierEntry> {
        while self.queued > 0 {
            let slot = self.slot(self.least);
            let least = self.least;
            let bucket = &mut self.ring[slot];
            if !self.head_sorted {
                let queued = bucket.len();
                bucket.retain(|&node| labels.get(node) == Some(Label::Tentative(least)));
                self.queued -= queued - bucket.len();
                bucket.sort_unstable();
                self.head_sorted = true;
                self.head_popped = 0;
            }
            if let Some(&node) = bucket.get(self.head_popped) {
                return Some(FrontierEntry::new(least, node));
            }
            bucket.clear();
            self.least += 1;
            self.head_sorted = false;
        }
        None
    }

    fn pop_head(&mut self) {
        self.head_popped += 1;
        self.queued -= 1;
    }

    fn live<'a>(&'a self, labels: &'a Labels) -> impl Iterator<Item = FrontierEntry> + 'a {
        self.ring
            .iter()
            .enumerate()
            .flat_map(move |(slot, bucket)| {
                bucket
                    .iter()
                    .filter_map(move |&node| match labels.get(node) {
                        Some(Label::Tentative(distance)) if self.slot(distance) == slot => {
                            Some(FrontierEntry::new(distance, node))
                        }
                        _ => None,
                    })
            })
    }
}

/// The per-thread arrays one reverse search works in.
struct Scratch {
    labels: Labels,
    buckets: Buckets,
    settles: Vec<(FlatWire, DelayT)>,
}

enum ScratchSlot {
    Unallocated,
    Idle(Box<Scratch>),
    Lent,
}

thread_local! {
    static SCRATCH: RefCell<ScratchSlot> = const { RefCell::new(ScratchSlot::Unallocated) };
}

impl Scratch {
    /// This thread's scratch, sized for `nodes` and a ring of `span`.
    /// Panics while another reverse search on this thread holds it.
    fn lend(nodes: usize, span: usize) -> Box<Self> {
        SCRATCH.with_borrow_mut(|slot| match std::mem::replace(slot, ScratchSlot::Lent) {
            ScratchSlot::Lent => panic!("one reverse search per thread holds the scratch"),
            ScratchSlot::Idle(scratch)
                if scratch.labels.stamped.len() == nodes && scratch.buckets.span() == span =>
            {
                scratch
            }
            ScratchSlot::Idle(_) | ScratchSlot::Unallocated => Box::new(Self {
                labels: Labels::new(nodes),
                buckets: Buckets::new(span),
                settles: Vec::new(),
            }),
        })
    }

    fn give_back(self: Box<Self>) {
        SCRATCH.with_borrow_mut(|slot| {
            assert!(
                matches!(slot, ScratchSlot::Lent),
                "the scratch comes back to the thread that lent it"
            );
            *slot = ScratchSlot::Idle(self);
        });
    }

    fn offer(&mut self, node: FlatWire, distance: DelayT, folded: &SettledNodes) {
        match self.labels.get(node) {
            Some(Label::Tentative(previous)) if distance < previous => {}
            Some(Label::Tentative(_) | Label::Settled(_)) => return,
            None => {
                if let Some(stored) = folded.get(node) {
                    self.labels.set(node, Label::Settled(stored));
                    return;
                }
            }
        }
        self.labels.set(node, Label::Tentative(distance));
        self.buckets.push(node, distance);
    }
}

/// The boundary and every label settled since it was loaded, with their queue.
struct Frontier {
    scratch: Option<Box<Scratch>>,
}

impl Drop for Frontier {
    fn drop(&mut self) {
        if let Some(scratch) = self.scratch.take() {
            scratch.give_back();
        }
    }
}

impl Frontier {
    fn load(boundary: &[FrontierEntry], radius: DelayT, nodes: usize, span: usize) -> Self {
        let mut scratch = Scratch::lend(nodes, span);
        scratch.labels.begin();
        scratch.buckets.reset(radius);
        scratch.settles.clear();
        for entry in boundary {
            scratch
                .labels
                .set(entry.node(), Label::Tentative(entry.distance()));
            scratch.buckets.push(entry.node(), entry.distance());
        }
        Self {
            scratch: Some(scratch),
        }
    }

    fn scratch(&self) -> &Scratch {
        self.scratch
            .as_deref()
            .expect("a live frontier holds its scratch")
    }

    fn scratch_mut(&mut self) -> &mut Scratch {
        self.scratch
            .as_deref_mut()
            .expect("a live frontier holds its scratch")
    }

    fn settled(&self, node: FlatWire, folded: &SettledNodes) -> Option<DelayT> {
        match self.scratch().labels.get(node) {
            Some(Label::Settled(distance)) => Some(distance),
            Some(Label::Tentative(_)) => None,
            None => folded.get(node),
        }
    }

    fn settle_next(&mut self) -> Option<FrontierEntry> {
        let scratch = self.scratch_mut();
        let entry = scratch.buckets.head(&scratch.labels)?;
        scratch
            .labels
            .set(entry.node(), Label::Settled(entry.distance()));
        scratch.buckets.pop_head();
        scratch.settles.push((entry.node(), entry.distance()));
        Some(entry)
    }

    fn radius(&mut self) -> Radius {
        let scratch = self.scratch_mut();
        scratch
            .buckets
            .head(&scratch.labels)
            .map_or(Radius::Exhausted, |entry| Radius::Open(entry.distance()))
    }

    fn relax_uphill(
        &mut self,
        arcs: &ReverseArcs,
        bbox: &BoundingBox,
        arrival: DelayT,
        node: FlatWire,
        folded: &SettledNodes,
    ) {
        let scratch = self.scratch_mut();
        arcs.for_each_uphill(node, bbox, |source, cost| {
            scratch.offer(source, arrival + cost, folded);
        });
    }

    fn fold(mut self, folded: &SettledNodes) -> (SettledNodes, Box<[FrontierEntry]>) {
        let scratch = self.scratch_mut();
        let settled = folded.merged(&mut scratch.settles);
        let mut boundary = Vec::with_capacity(scratch.buckets.live(&scratch.labels).count());
        boundary.extend(scratch.buckets.live(&scratch.labels));
        (settled, boundary.into_boxed_slice())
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
        Self {
            sink,
            bbox,
            floor_penalty,
            settled: SettledNodes::default(),
            boundary: Box::new([FrontierEntry::new(0, ctx.chipdb().flat_wires().flat(sink))]),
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

    /// Open the reverse search for one forward search. The boundary is not
    /// loaded until the first [`ReverseSearch::settle_next`].
    pub fn reverse_search<'a>(&'a mut self, ctx: &'a Context) -> ReverseSearch<'a> {
        let radius = self.radius;
        ReverseSearch {
            ctx,
            cost_to_go: self,
            frontier: None,
            radius,
        }
    }

    fn load_frontier(&self, ctx: &Context, radius: DelayT) -> Frontier {
        assert_eq!(
            least_distance(&self.boundary),
            Radius::Open(radius),
            "the radius is the least boundary distance"
        );
        let span = self.floor_penalty.0 + ctx.reverse_arcs().max_cost() + 1;
        Frontier::load(
            &self.boundary,
            radius,
            ctx.chipdb().flat_wires().len(),
            usize::try_from(span).expect("the ring span is positive"),
        )
    }

    #[cfg(feature = "router-profile")]
    pub fn footprint(&self, ctx: &Context) -> Footprint {
        let flat_wires = ctx.chipdb().flat_wires();
        Footprint {
            settled: self.settled.len(),
            boundary: self.boundary.len(),
            retained_bytes: self.settled.retained_bytes() + size_of_val(&*self.boundary),
            tiles: self
                .settled
                .iter()
                .collect::<Vec<_>>()
                .chunk_by(|&(a, _), &(b, _)| flat_wires.wire(a).tile() == flat_wires.wire(b).tile())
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
    pub fn settled_keys<'a>(&'a self, ctx: &'a Context) -> impl Iterator<Item = WireId> + 'a {
        let flat_wires = ctx.chipdb().flat_wires();
        self.settled.iter().map(|(node, _)| flat_wires.wire(node))
    }

    /// Lower bound on the nRoute cost from `node` to the sink: the settled
    /// distance, else the frontier radius, else [`UNREACHABLE`].
    pub fn lower_bound(&self, ctx: &Context, node: WireId) -> DelayT {
        match (
            self.settled.get(ctx.chipdb().flat_wires().flat(node)),
            self.radius,
        ) {
            (Some(distance), _) => distance,
            (None, Radius::Open(radius)) => radius,
            (None, Radius::Exhausted) => UNREACHABLE,
        }
    }
}

/// The reverse search of one [`CostToGo`], live for one forward search.
pub struct ReverseSearch<'a> {
    ctx: &'a Context,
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
    pub fn node(&self, canonical: WireId) -> FlatWire {
        self.ctx.chipdb().flat_wires().flat(canonical)
    }

    pub fn reach(&self, node: FlatWire) -> Reach {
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
    pub fn settle_next(&mut self) -> Option<(FlatWire, DelayT)> {
        let Radius::Open(radius) = self.radius else {
            return None;
        };
        let ctx = self.ctx;
        let cost_to_go = &*self.cost_to_go;
        let frontier = self
            .frontier
            .get_or_insert_with(|| cost_to_go.load_frontier(ctx, radius));
        let entry = frontier
            .settle_next()
            .expect("an open radius belongs to a live frontier entry");
        frontier.relax_uphill(
            ctx.reverse_arcs(),
            &cost_to_go.bbox,
            entry.distance() + cost_to_go.floor_penalty.0,
            entry.node(),
            &cost_to_go.settled,
        );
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
