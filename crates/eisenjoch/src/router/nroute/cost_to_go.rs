//! Per-sink cost-to-go lower bound for nRoute, from a reverse Dijkstra over
//! congestion-free edge costs that resumes across searches and passes
//! (Silver's Reverse Resumable A*). Between searches the settled distances,
//! the boundary of tentative labels and the radius persist; a
//! [`ReverseSearch`] loads the boundary on its first settle and folds the
//! settled and tentative labels back when it closes. Given the net's
//! [`ForwardField`], a search pops by d + min(F, cap), which settles towards
//! the net's tree and keeps every settled d exact.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rustc_hash::FxHashSet;

use crate::chipdb::{NodeId, NodeMap, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::router::search::astar::arc_cost;

use super::forward_field::{ForwardField, TreeStamp, CAP_DIVISOR};
use super::DelayWeight;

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

    pub fn get(self) -> DelayT {
        self.0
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

/// The least distance or key among the tentative labels, or `Exhausted`
/// once none is left.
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
    fn new(distance: DelayT, node: NodeId) -> Self {
        let distance = u32::try_from(distance).expect("a cost-to-go distance is non-negative");
        Self((u64::from(distance) << 32) | u64::from(node.raw()))
    }

    fn distance(self) -> DelayT {
        (self.0 >> 32) as DelayT
    }

    fn node(self) -> NodeId {
        NodeId::from_raw(self.0 as u32)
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

    fn least(&self) -> Option<DelayT> {
        match self {
            Self::Narrow(distances) => distances.iter().min().copied().map(DelayT::from),
            Self::Wide(distances) => distances.iter().min().copied(),
        }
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

/// Distances in node order. Nodes that share their top 16 bits form
/// one group, so an entry keeps only its low 16 bits; both levels bisect.
#[derive(Default)]
struct NodeDistances {
    group_highs: Box<[u16]>,
    group_ends: Box<[u32]>,
    lows: Box<[u16]>,
    distances: Distances,
}

fn split(node: NodeId) -> (u16, u16) {
    ((node.raw() >> 16) as u16, node.raw() as u16)
}

fn join(high: u16, low: u16) -> NodeId {
    NodeId::from_raw((u32::from(high) << 16) | u32::from(low))
}

impl NodeDistances {
    fn len(&self) -> usize {
        self.lows.len()
    }

    fn group(&self, group: usize) -> std::ops::Range<usize> {
        let start = group
            .checked_sub(1)
            .map_or(0, |previous| self.group_ends[previous]);
        start as usize..self.group_ends[group] as usize
    }

    fn get(&self, node: NodeId) -> Option<DelayT> {
        let (high, low) = split(node);
        let group = self.group(self.group_highs.binary_search(&high).ok()?);
        let offset = self.lows[group.clone()].binary_search(&low).ok()?;
        Some(self.distances.get(group.start + offset))
    }

    fn iter(&self) -> impl Iterator<Item = (NodeId, DelayT)> + '_ {
        self.group_highs
            .iter()
            .enumerate()
            .flat_map(move |(group, &high)| {
                self.group(group)
                    .map(move |index| (join(high, self.lows[index]), self.distances.get(index)))
            })
    }

    /// The least of `limit` and d + `potential` of every node held.
    fn least_key(&self, limit: DelayT, potential: impl Fn(NodeId) -> DelayT) -> DelayT {
        match &self.distances {
            Distances::Narrow(distances) => self.least_key_of(distances, limit, potential),
            Distances::Wide(distances) => self.least_key_of(distances, limit, potential),
        }
    }

    fn least_key_of<D: Copy + Into<DelayT>>(
        &self,
        distances: &[D],
        limit: DelayT,
        potential: impl Fn(NodeId) -> DelayT,
    ) -> DelayT {
        let mut least = limit;
        for (group, &high) in self.group_highs.iter().enumerate() {
            let members = self.group(group);
            for (&low, &distance) in self.lows[members.clone()].iter().zip(&distances[members]) {
                let distance = distance.into();
                if distance < least {
                    least = least.min(distance + potential(join(high, low)));
                }
            }
        }
        least
    }

    /// The least distance held, or `Exhausted` when none is.
    fn radius(&self) -> Radius {
        self.distances
            .least()
            .map_or(Radius::Exhausted, Radius::Open)
    }

    /// This store with `fresh` merged in, every array allocated at its final
    /// length. Panics if `fresh` holds a node already stored.
    fn merged(&self, fresh: &mut [(NodeId, DelayT)]) -> Self {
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

/// A tentative label waits as `Capped` in the queue ordered by d, under key
/// d + cap, or as `Near` in the queue keyed by d + F, once F lies below the cap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Label {
    Capped(DelayT),
    Near(DelayT),
    Settled(DelayT),
}

impl Label {
    fn pack(self) -> u32 {
        let (distance, tag) = match self {
            Self::Capped(distance) => (distance, 0),
            Self::Near(distance) => (distance, 1),
            Self::Settled(distance) => (distance, 2),
        };
        let distance = u32::try_from(distance).expect("a cost-to-go distance is non-negative");
        assert!(
            distance < 1 << 30,
            "a cost-to-go distance {distance} fits in 30 bits"
        );
        (distance << 2) | tag
    }

    fn unpack(packed: u32) -> Self {
        let distance = (packed >> 2) as DelayT;
        match packed & 3 {
            0 => Self::Capped(distance),
            1 => Self::Near(distance),
            _ => Self::Settled(distance),
        }
    }

    fn tentative(self) -> Option<DelayT> {
        match self {
            Self::Capped(distance) | Self::Near(distance) => Some(distance),
            Self::Settled(_) => None,
        }
    }
}

/// The packed [`Label`] of every node one reverse search has reached.
#[derive(Default)]
struct Labels(NodeMap<u32>);

impl Labels {
    #[inline]
    fn get(&self, node: NodeId) -> Option<Label> {
        self.0.get(node).copied().map(Label::unpack)
    }

    #[inline]
    fn set(&mut self, node: NodeId, label: Label) {
        self.0.insert(node, label.pack());
    }
}

/// A tentative label under a fixed order key, compared by `(key, node)` only.
#[derive(Clone, Copy, Debug)]
struct Keyed {
    order: FrontierEntry,
    distance: DelayT,
}

impl Keyed {
    fn new(key: DelayT, node: NodeId, distance: DelayT) -> Self {
        Self {
            order: FrontierEntry::new(key, node),
            distance,
        }
    }

    fn key(self) -> DelayT {
        self.order.distance()
    }

    fn node(self) -> NodeId {
        self.order.node()
    }
}

impl PartialEq for Keyed {
    fn eq(&self, other: &Self) -> bool {
        self.order == other.order
    }
}

impl Eq for Keyed {}

impl PartialOrd for Keyed {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Keyed {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.order.cmp(&other.order)
    }
}

/// Which queue a tentative node joins: the capped queue, the capped queue
/// with a field label for a later promotion, or the near queue under d + F.
enum Class {
    Capped,
    Pending(DelayT),
    Near(DelayT),
}

/// pi = min(F, cap) over the net's forward field, or 0 without one. Within
/// one search the cap only rises; the field is settled below it.
struct Potential<'a> {
    field: Option<&'a mut ForwardField>,
    cap: DelayT,
}

impl Potential<'_> {
    /// pi(node). Panics unless the field is settled below the cap.
    fn of(&self, node: NodeId) -> DelayT {
        self.field.as_deref().map_or(0, |field| {
            field
                .label(node)
                .map_or(self.cap, |distance| distance.min(self.cap))
        })
    }

    #[inline]
    fn class(&self, node: NodeId) -> Class {
        let Some(field) = self.field.as_deref() else {
            return Class::Capped;
        };
        match field.label(node) {
            Some(distance) if distance < self.cap => Class::Near(distance),
            Some(distance) => Class::Pending(distance),
            None => Class::Capped,
        }
    }
}

/// The least live entry of the two queues, the order key packed with its node.
#[derive(Clone, Copy)]
struct Head {
    order: FrontierEntry,
    distance: DelayT,
    near: bool,
}

impl Head {
    fn key(self) -> DelayT {
        self.order.distance()
    }

    fn node(self) -> NodeId {
        self.order.node()
    }
}

/// The capped queue in d order, whose keys all carry the same cap, the near
/// queue under fixed keys d + F, and the capped nodes with a field label, in
/// label order. A capped node joins the near queue when the cap passes its
/// label or the field settles it below the cap, so no key rises in place.
#[derive(Default)]
struct Queues {
    capped: BinaryHeap<Reverse<FrontierEntry>>,
    near: BinaryHeap<Reverse<Keyed>>,
    pending: BinaryHeap<Reverse<Keyed>>,
    promoted: u32,
}

/// The per-thread arrays one reverse search works in.
#[derive(Default)]
struct Scratch {
    labels: Labels,
    queues: Queues,
    settles: Vec<(NodeId, DelayT)>,
    boundary: Vec<(NodeId, DelayT)>,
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
    /// This thread's scratch.
    /// Panics while another reverse search on this thread holds it.
    fn lend() -> Box<Self> {
        SCRATCH.with_borrow_mut(|slot| match std::mem::replace(slot, ScratchSlot::Lent) {
            ScratchSlot::Lent => panic!("one reverse search per thread holds the scratch"),
            ScratchSlot::Idle(scratch) => scratch,
            ScratchSlot::Unallocated => Box::default(),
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

    fn offer(
        &mut self,
        node: NodeId,
        distance: DelayT,
        folded: &NodeDistances,
        potential: &Potential,
    ) {
        match self.labels.get(node) {
            Some(label) => match label.tentative() {
                Some(previous) if distance < previous => {}
                Some(_) | None => return,
            },
            None => {
                if let Some(stored) = folded.get(node) {
                    self.labels.set(node, Label::Settled(stored));
                    return;
                }
            }
        }
        match potential.class(node) {
            Class::Near(field) => {
                self.labels.set(node, Label::Near(distance));
                self.queues
                    .near
                    .push(Reverse(Keyed::new(distance + field, node, distance)));
            }
            Class::Pending(field) => {
                self.labels.set(node, Label::Capped(distance));
                self.queues
                    .capped
                    .push(Reverse(FrontierEntry::new(distance, node)));
                self.queues
                    .pending
                    .push(Reverse(Keyed::new(field, node, distance)));
            }
            Class::Capped => {
                self.labels.set(node, Label::Capped(distance));
                self.queues
                    .capped
                    .push(Reverse(FrontierEntry::new(distance, node)));
            }
        }
    }

    /// Move a capped node whose F now lies below the cap to the near queue.
    fn promote(&mut self, node: NodeId, field: DelayT) {
        if let Some(Label::Capped(distance)) = self.labels.get(node) {
            self.labels.set(node, Label::Near(distance));
            self.queues
                .near
                .push(Reverse(Keyed::new(distance + field, node, distance)));
            self.queues.promoted += 1;
        }
    }

    /// The least live entry under `cap`, dropping stale entries on the way.
    fn head(&mut self, cap: DelayT) -> Option<Head> {
        let labels = &self.labels;
        let queues = &mut self.queues;
        while let Some(&Reverse(entry)) = queues.capped.peek() {
            if labels.get(entry.node()) == Some(Label::Capped(entry.distance())) {
                break;
            }
            queues.capped.pop();
        }
        while let Some(&Reverse(keyed)) = queues.near.peek() {
            if labels.get(keyed.node()) == Some(Label::Near(keyed.distance)) {
                break;
            }
            queues.near.pop();
        }
        let capped = queues.capped.peek().map(|&Reverse(entry)| Head {
            order: FrontierEntry::new(entry.distance() + cap, entry.node()),
            distance: entry.distance(),
            near: false,
        });
        let near = queues.near.peek().map(|&Reverse(keyed)| Head {
            order: keyed.order,
            distance: keyed.distance,
            near: true,
        });
        match (capped, near) {
            (Some(capped), Some(near)) if near.order < capped.order => Some(near),
            (Some(capped), _) => Some(capped),
            (None, near) => near,
        }
    }

    fn live(&self) -> impl Iterator<Item = (NodeId, DelayT)> + '_ {
        let capped = self
            .queues
            .capped
            .iter()
            .map(|&Reverse(entry)| entry)
            .map(|entry| (entry.node(), entry.distance()))
            .filter(|&(node, distance)| self.labels.get(node) == Some(Label::Capped(distance)));
        let near = self
            .queues
            .near
            .iter()
            .map(|&Reverse(keyed)| (keyed.node(), keyed.distance))
            .filter(|&(node, distance)| self.labels.get(node) == Some(Label::Near(distance)));
        capped.chain(near)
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
    fn load(boundary: &NodeDistances, nodes: usize, potential: &Potential) -> Self {
        let mut scratch = Scratch::lend();
        scratch.labels.0.reset(nodes);
        scratch.settles.clear();
        scratch.queues.promoted = 0;
        let mut capped = std::mem::take(&mut scratch.queues.capped).into_vec();
        let mut pending = std::mem::take(&mut scratch.queues.pending).into_vec();
        let mut near = std::mem::take(&mut scratch.queues.near).into_vec();
        capped.clear();
        pending.clear();
        near.clear();
        for (node, distance) in boundary.iter() {
            match potential.class(node) {
                Class::Near(field) => {
                    scratch.labels.set(node, Label::Near(distance));
                    near.push(Reverse(Keyed::new(distance + field, node, distance)));
                    continue;
                }
                Class::Pending(field) => pending.push(Reverse(Keyed::new(field, node, distance))),
                Class::Capped => {}
            }
            scratch.labels.set(node, Label::Capped(distance));
            capped.push(Reverse(FrontierEntry::new(distance, node)));
        }
        scratch.queues.capped = BinaryHeap::from(capped);
        scratch.queues.pending = BinaryHeap::from(pending);
        scratch.queues.near = BinaryHeap::from(near);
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

    fn settled(&self, node: NodeId, folded: &NodeDistances) -> Option<DelayT> {
        match self.scratch().labels.get(node) {
            Some(Label::Settled(distance)) => Some(distance),
            Some(Label::Capped(_) | Label::Near(_)) => None,
            None => folded.get(node),
        }
    }

    fn settle_next(&mut self, cap: DelayT) -> Option<Head> {
        let scratch = self.scratch_mut();
        let head = scratch.head(cap)?;
        if head.near {
            scratch.queues.near.pop();
        } else {
            scratch.queues.capped.pop();
        }
        scratch
            .labels
            .set(head.node(), Label::Settled(head.distance));
        scratch.settles.push((head.node(), head.distance));
        Some(head)
    }

    fn head(&mut self, cap: DelayT) -> Option<Head> {
        self.scratch_mut().head(cap)
    }

    /// Raise the cap to `least_key` / [`CAP_DIVISOR`] when that is higher,
    /// settling the field below it and promoting each capped node it passes.
    fn raise(&mut self, ctx: &Context, potential: &mut Potential, least_key: DelayT) -> bool {
        let Some(field) = potential.field.as_deref_mut() else {
            return false;
        };
        let cap = least_key / CAP_DIVISOR;
        if cap <= potential.cap {
            return false;
        }
        let scratch = self.scratch_mut();
        field.settle_below(ctx, cap, |node, distance| scratch.promote(node, distance));
        while let Some(&Reverse(pending)) = scratch.queues.pending.peek() {
            if pending.key() >= cap {
                break;
            }
            scratch.queues.pending.pop();
            scratch.promote(pending.node(), pending.key());
        }
        potential.cap = cap;
        true
    }

    fn promoted(&self) -> u32 {
        self.scratch().queues.promoted
    }

    fn relax_uphill(
        &mut self,
        ctx: &Context,
        cost_to_go: &CostToGo,
        arrival: DelayT,
        node: NodeId,
        potential: &Potential,
    ) {
        let CostToGo {
            bbox,
            weight,
            settled,
            ..
        } = cost_to_go;
        let scratch = self.scratch_mut();
        for arcs in ctx.chipdb().routing_graph().uphill(node) {
            let (x, y) = arcs.tile_xy();
            if !bbox.contains(x, y) {
                continue;
            }
            for arc in arcs.iter() {
                let distance = arrival + weight.scale_cost(arc_cost(ctx, &arc));
                scratch.offer(arc.node, distance, settled, potential);
            }
        }
    }

    fn fold(mut self, folded: &NodeDistances) -> (NodeDistances, NodeDistances) {
        let scratch = self.scratch_mut();
        let settled = folded.merged(&mut scratch.settles);
        let mut live = std::mem::take(&mut scratch.boundary);
        live.clear();
        live.extend(scratch.live());
        let boundary = NodeDistances::default().merged(&mut live);
        scratch.boundary = live;
        (settled, boundary)
    }
}

/// The least key of a closed boundary under the potential of one tree.
#[derive(Clone, Copy)]
struct TreeBound {
    tree: TreeStamp,
    cap: DelayT,
    least_key: DelayT,
}

/// Exact congestion-free distance to `sink` of every node settled so far,
/// over pips whose tile lies in `bbox`, with every pip delay scaled by `weight`.
pub struct CostToGo {
    sink: WireId,
    bbox: BoundingBox,
    weight: DelayWeight,
    floor_penalty: FloorPenalty,
    settled: NodeDistances,
    boundary: NodeDistances,
    radius: Radius,
    tree_bound: Option<TreeBound>,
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
            weight: DelayWeight::UNIT,
            floor_penalty,
            settled: NodeDistances::default(),
            boundary: NodeDistances::default()
                .merged(&mut [(ctx.chipdb().routing_graph().node(sink), 0)]),
            radius: Radius::Open(0),
            tree_bound: None,
        }
    }

    /// Forget every distance and restart under `weight` rounded down, unless
    /// the distances already bound searches of that weight closely.
    pub fn fit_weight(&mut self, ctx: &Context, weight: DelayWeight) {
        if !self.weight.bounds(weight) {
            *self = Self {
                weight: weight.rounded_down(),
                ..Self::new(ctx, self.sink, self.bbox, self.floor_penalty)
            };
        }
    }

    /// The `sources` this cost-to-go has settled, with their distances. `field`
    /// must hold exactly `sources`, all at 0.
    pub fn settled_sources(
        &self,
        ctx: &Context,
        sources: &FxHashSet<WireId>,
        field: &ForwardField,
    ) -> Vec<(NodeId, DelayT)> {
        if self.settled.len() < sources.len() {
            let settled = self.settled.iter();
            return settled.filter(|&(node, _)| field.is_seed(node)).collect();
        }
        let graph = ctx.chipdb().routing_graph();
        let nodes = sources.iter().map(|&source| graph.node(source));
        nodes
            .filter_map(|node| Some((node, self.settled.get(node)?)))
            .collect()
    }

    pub fn weight(&self) -> DelayWeight {
        self.weight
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

    /// Open the reverse search for one forward search, directed by `field`
    /// when given. The boundary is not loaded until the first
    /// [`ReverseSearch::settle_next`]. Panics if `field` covers another box.
    pub fn reverse_search<'a>(
        &'a mut self,
        ctx: &'a Context,
        field: Option<&'a mut ForwardField>,
    ) -> ReverseSearch<'a> {
        if let Some(field) = &field {
            assert_eq!(
                field.bbox(),
                &self.bbox,
                "a forward field directs only a reverse search in its own box"
            );
        }
        let known = field.as_deref().and_then(|field| {
            self.tree_bound
                .filter(|bound| bound.tree == field.tree() && self.radius != Radius::Exhausted)
        });
        let (least_key, cap) = known.map_or((self.radius, 0), |bound| {
            (Radius::Open(bound.least_key), bound.cap)
        });
        ReverseSearch {
            ctx,
            cost_to_go: self,
            frontier: None,
            potential: Potential { field, cap },
            least_key,
        }
    }

    fn load_frontier(&self, ctx: &Context, potential: &Potential) -> Frontier {
        assert_eq!(
            self.boundary.radius(),
            self.radius,
            "the radius is the least boundary distance"
        );
        Frontier::load(
            &self.boundary,
            ctx.chipdb().routing_graph().nodes(),
            potential,
        )
    }

    #[cfg(feature = "router-profile")]
    pub fn footprint(&self, ctx: &Context) -> Footprint {
        let graph = ctx.chipdb().routing_graph();
        Footprint {
            settled: self.settled.len(),
            boundary: self.boundary.len(),
            retained_bytes: self.settled.retained_bytes() + self.boundary.retained_bytes(),
            tiles: self
                .settled
                .iter()
                .collect::<Vec<_>>()
                .chunk_by(|&(a, _), &(b, _)| graph.wire(a).tile() == graph.wire(b).tile())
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
        let graph = ctx.chipdb().routing_graph();
        self.settled.iter().map(|(node, _)| graph.wire(node))
    }

    /// Lower bound on the nRoute cost from `node` to the sink: the settled
    /// distance, else [`Self::unsettled_bound`].
    pub fn lower_bound(&self, ctx: &Context, node: WireId) -> DelayT {
        self.settled
            .get(ctx.chipdb().routing_graph().node(node))
            .unwrap_or_else(|| self.unsettled_bound())
    }

    /// Lower bound on the distance of every unsettled node: the least boundary
    /// distance, else [`UNREACHABLE`]. Settled distances may exceed it.
    pub fn unsettled_bound(&self) -> DelayT {
        match self.radius {
            Radius::Open(radius) => radius,
            Radius::Exhausted => UNREACHABLE,
        }
    }
}

/// The reverse search of one [`CostToGo`], live for one forward search.
pub struct ReverseSearch<'a> {
    ctx: &'a Context,
    cost_to_go: &'a mut CostToGo,
    frontier: Option<Frontier>,
    potential: Potential<'a>,
    least_key: Radius,
}

impl ReverseSearch<'_> {
    pub fn bbox(&self) -> &BoundingBox {
        &self.cost_to_go.bbox
    }

    /// Raise the cap, and with it the least key, as far as the stored boundary
    /// allows without loading it. False once the frontier is loaded or when the
    /// least key stays, so only a settle can raise it.
    pub fn tighten(&mut self) -> bool {
        let Radius::Open(stored) = self.least_key else {
            return false;
        };
        let Some(field) = self.potential.field.as_deref_mut() else {
            return false;
        };
        let boundary = &self.cost_to_go.boundary;
        let Radius::Open(radius) = self.cost_to_go.radius else {
            return false;
        };
        let mut least = stored;
        while self.frontier.is_none() && least / CAP_DIVISOR > self.potential.cap {
            let cap = least / CAP_DIVISOR;
            field.settle_below(self.ctx, cap, |_, _| {});
            self.potential.cap = cap;
            least = boundary.least_key(radius + cap, |node| {
                field.label(node).map_or(cap, |distance| distance.min(cap))
            });
        }
        self.least_key = Radius::Open(least);
        least > stored
    }

    /// Whether the directing field holds `node` as a source.
    #[inline]
    pub fn holds_source(&self, node: NodeId) -> bool {
        let field = self.potential.field.as_deref();
        field.is_some_and(|field| field.is_seed(node))
    }

    /// The least key d + pi among the tentative labels. An unsettled node u
    /// has d(u) >= least key - pi(u).
    pub fn least_key(&self) -> Radius {
        self.least_key
    }

    /// The cap on pi, so pi(u) <= min(cap, F(u)) for every node u.
    pub fn potential_cap(&self) -> DelayT {
        self.potential.cap
    }

    /// Capped nodes this search moved to the near queue as the cap passed F.
    pub fn promoted(&self) -> u32 {
        self.frontier.as_ref().map_or(0, Frontier::promoted)
    }

    /// Nodes the directing field has settled since it was made.
    #[cfg(feature = "router-profile")]
    pub fn field_settles(&self) -> u64 {
        self.potential
            .field
            .as_deref()
            .map_or(0, ForwardField::settles)
    }

    pub fn reach(&self, node: NodeId) -> Reach {
        let folded = &self.cost_to_go.settled;
        let settled = match &self.frontier {
            Some(frontier) => frontier.settled(node, folded),
            None => folded.get(node),
        };
        match (settled, self.least_key) {
            (Some(distance), _) => Reach::Settled(distance),
            (None, Radius::Open(_)) => Reach::BeyondRadius,
            (None, Radius::Exhausted) => Reach::Unreachable,
        }
    }

    /// Settle the tentative node of least key and return it with its
    /// distance, or `None` once the box is exhausted.
    pub fn settle_next(&mut self) -> Option<(NodeId, DelayT)> {
        let Radius::Open(least_key) = self.least_key else {
            return None;
        };
        let ctx = self.ctx;
        let cost_to_go = &*self.cost_to_go;
        let potential = &mut self.potential;
        let frontier = self.frontier.get_or_insert_with(|| {
            if let Some(field) = potential.field.as_deref_mut() {
                field.settle_below(ctx, potential.cap, |_, _| {});
            }
            cost_to_go.load_frontier(ctx, potential)
        });
        let head = frontier
            .settle_next(potential.cap)
            .expect("an open least key belongs to a live frontier entry");
        assert_eq!(head.key(), least_key, "the settle pops the least key");
        assert_eq!(
            head.key(),
            head.distance + potential.of(head.node()),
            "{:?} settles under its key d + pi",
            head.node()
        );
        frontier.relax_uphill(
            ctx,
            cost_to_go,
            head.distance + cost_to_go.floor_penalty.0,
            head.node(),
            potential,
        );
        let mut next = frontier.head(potential.cap);
        if let Some(least) = next {
            if frontier.raise(ctx, potential, least.key()) {
                next = frontier.head(potential.cap);
            }
        }
        self.least_key = next.map_or(Radius::Exhausted, |least| {
            assert!(
                least.key() >= least_key,
                "the least key {} never falls below a settled key {least_key}",
                least.key()
            );
            Radius::Open(least.key())
        });
        Some((head.node(), head.distance))
    }

    /// Fold what this search settled into the compact store and keep its
    /// tentative labels as the boundary.
    pub fn close(self) {
        self.cost_to_go.tree_bound = match (&self.potential.field, self.least_key) {
            (Some(field), Radius::Open(least_key)) => Some(TreeBound {
                tree: field.tree(),
                cap: self.potential.cap,
                least_key,
            }),
            (None, _) | (_, Radius::Exhausted) => None,
        };
        if let Some(frontier) = self.frontier {
            let (settled, boundary) = frontier.fold(&self.cost_to_go.settled);
            self.cost_to_go.radius = boundary.radius();
            self.cost_to_go.settled = settled;
            self.cost_to_go.boundary = boundary;
        }
    }
}
