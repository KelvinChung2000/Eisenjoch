//! The tentative labels of one reverse search and the queues that order them.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::cost_to_go::CostToGo;
use super::forward_field::ForwardField;
use super::lent::{Lent, Slot};
use super::node_distances::{NodeDistances, NodeEntry};
use crate::chipdb::{NodeId, NodeMap};
use crate::common::DelayT;
use crate::context::Context;
use crate::router::search::astar::arc_cost;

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

/// A tentative node in the queue of [`Label::Near`], ordered by its key d + F. A node never
/// waits twice under one key, as both d and F only fall.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Near {
    key: NodeEntry,
    distance: DelayT,
}

impl Near {
    fn new(node: NodeId, distance: DelayT, field: DelayT) -> Self {
        Self {
            key: NodeEntry::new(distance + field, node),
            distance,
        }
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
pub(super) struct Potential<'a> {
    pub(super) field: Option<&'a mut ForwardField>,
    pub(super) cap: DelayT,
}

impl Potential<'_> {
    /// pi(node). Panics unless the field is settled below the cap.
    pub(super) fn of(&self, node: NodeId) -> DelayT {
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

/// The least live entry of the two queues.
#[derive(Clone, Copy)]
pub(super) struct Head {
    key: NodeEntry,
    pub(super) distance: DelayT,
    near: bool,
}

impl Head {
    pub(super) fn key(self) -> DelayT {
        self.key.distance()
    }

    pub(super) fn node(self) -> NodeId {
        self.key.node()
    }
}

/// The boundary of one sink and every label settled since it was loaded. The keys of `capped`
/// all carry the same cap. A capped node joins `near` when the cap passes its field label or
/// the field settles it below the cap, so no key rises in place.
#[derive(Default)]
pub(super) struct Frontier {
    labels: Labels,
    capped: BinaryHeap<Reverse<NodeEntry>>,
    near: BinaryHeap<Reverse<Near>>,
    /// The capped nodes with a field label, by that label.
    pending: BinaryHeap<Reverse<NodeEntry>>,
    promoted: u32,
    settles: Vec<(NodeId, DelayT)>,
    boundary: Vec<(NodeId, DelayT)>,
}

thread_local! {
    static FRONTIER: RefCell<Slot<Frontier>> = const { RefCell::new(Slot::Unallocated) };
}

/// The cleared buffer of `heap`, to refill and heapify at once.
fn emptied<T: Ord>(heap: &mut BinaryHeap<T>) -> Vec<T> {
    let mut entries = std::mem::take(heap).into_vec();
    entries.clear();
    entries
}

impl Frontier {
    /// This thread's frontier, holding `boundary` over a graph of `nodes` nodes.
    pub(super) fn load(
        boundary: &NodeDistances,
        nodes: usize,
        potential: &Potential,
    ) -> Lent<Self> {
        let mut lent = Lent::take(&FRONTIER);
        let frontier = &mut *lent;
        frontier.labels.0.reset(nodes);
        frontier.settles.clear();
        frontier.promoted = 0;
        let mut capped = emptied(&mut frontier.capped);
        let mut pending = emptied(&mut frontier.pending);
        let mut near = emptied(&mut frontier.near);
        for (node, distance) in boundary.iter() {
            match potential.class(node) {
                Class::Near(field) => {
                    frontier.labels.set(node, Label::Near(distance));
                    near.push(Reverse(Near::new(node, distance, field)));
                    continue;
                }
                Class::Pending(field) => pending.push(Reverse(NodeEntry::new(field, node))),
                Class::Capped => {}
            }
            frontier.labels.set(node, Label::Capped(distance));
            capped.push(Reverse(NodeEntry::new(distance, node)));
        }
        frontier.capped = BinaryHeap::from(capped);
        frontier.pending = BinaryHeap::from(pending);
        frontier.near = BinaryHeap::from(near);
        lent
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
                self.near.push(Reverse(Near::new(node, distance, field)));
            }
            Class::Pending(field) => {
                self.labels.set(node, Label::Capped(distance));
                self.capped.push(Reverse(NodeEntry::new(distance, node)));
                self.pending.push(Reverse(NodeEntry::new(field, node)));
            }
            Class::Capped => {
                self.labels.set(node, Label::Capped(distance));
                self.capped.push(Reverse(NodeEntry::new(distance, node)));
            }
        }
    }

    /// Move a capped node whose F now lies below the cap to the near queue.
    fn promote(&mut self, node: NodeId, field: DelayT) {
        if let Some(Label::Capped(distance)) = self.labels.get(node) {
            self.labels.set(node, Label::Near(distance));
            self.near.push(Reverse(Near::new(node, distance, field)));
            self.promoted += 1;
        }
    }

    /// The least live entry under `cap`, dropping stale entries on the way.
    pub(super) fn head(&mut self, cap: DelayT) -> Option<Head> {
        while let Some(&Reverse(entry)) = self.capped.peek() {
            if self.labels.get(entry.node()) == Some(Label::Capped(entry.distance())) {
                break;
            }
            self.capped.pop();
        }
        while let Some(&Reverse(Near { key, distance })) = self.near.peek() {
            if self.labels.get(key.node()) == Some(Label::Near(distance)) {
                break;
            }
            self.near.pop();
        }
        let capped = self.capped.peek().map(|&Reverse(entry)| Head {
            key: NodeEntry::new(entry.distance() + cap, entry.node()),
            distance: entry.distance(),
            near: false,
        });
        let near = self
            .near
            .peek()
            .map(|&Reverse(Near { key, distance })| Head {
                key,
                distance,
                near: true,
            });
        match (capped, near) {
            (Some(capped), Some(near)) if near.key < capped.key => Some(near),
            (Some(capped), _) => Some(capped),
            (None, near) => near,
        }
    }

    fn live(&self) -> impl Iterator<Item = (NodeId, DelayT)> + '_ {
        let capped = self
            .capped
            .iter()
            .map(|&Reverse(entry)| (entry.node(), entry.distance()))
            .filter(|&(node, distance)| self.labels.get(node) == Some(Label::Capped(distance)));
        let near = self
            .near
            .iter()
            .map(|&Reverse(Near { key, distance })| (key.node(), distance))
            .filter(|&(node, distance)| self.labels.get(node) == Some(Label::Near(distance)));
        capped.chain(near)
    }

    pub(super) fn settled(&self, node: NodeId, folded: &NodeDistances) -> Option<DelayT> {
        match self.labels.get(node) {
            Some(Label::Settled(distance)) => Some(distance),
            Some(Label::Capped(_) | Label::Near(_)) => None,
            None => folded.get(node),
        }
    }

    pub(super) fn settle_next(&mut self, cap: DelayT) -> Option<Head> {
        let head = self.head(cap)?;
        if head.near {
            self.near.pop();
        } else {
            self.capped.pop();
        }
        self.labels.set(head.node(), Label::Settled(head.distance));
        self.settles.push((head.node(), head.distance));
        Some(head)
    }

    /// Let the field settle one node for the one settled here, raise the cap to
    /// the level it reaches and promote each capped node the cap passes.
    pub(super) fn raise(
        &mut self,
        ctx: &Context,
        potential: &mut Potential,
        least_key: DelayT,
    ) -> bool {
        let Some(field) = potential.field.as_deref_mut() else {
            return false;
        };
        field.earn();
        let cap = field.advance(ctx, 1, least_key, |node, distance| {
            self.promote(node, distance);
        });
        if cap <= potential.cap {
            return false;
        }
        while let Some(&Reverse(pending)) = self.pending.peek() {
            if pending.distance() >= cap {
                break;
            }
            self.pending.pop();
            self.promote(pending.node(), pending.distance());
        }
        potential.cap = cap;
        true
    }

    pub(super) fn promoted(&self) -> u32 {
        self.promoted
    }

    /// Offer every node uphill of `node` its distance when `arrival` is the cost to enter `node`.
    pub(super) fn relax_uphill(
        &mut self,
        ctx: &Context,
        cost_to_go: &CostToGo,
        arrival: DelayT,
        node: NodeId,
        potential: &Potential,
    ) {
        for arcs in ctx.chipdb().routing_graph().uphill(node) {
            let (x, y) = arcs.tile_xy();
            if !cost_to_go.bbox.contains(x, y) {
                continue;
            }
            for arc in arcs.iter() {
                let distance = arrival + cost_to_go.weight.scale_cost(arc_cost(ctx, &arc));
                self.offer(arc.node, distance, &cost_to_go.settled, potential);
            }
        }
    }

    /// `folded` with every settle of this search, and the tentative labels left.
    pub(super) fn fold(&mut self, folded: &NodeDistances) -> (NodeDistances, NodeDistances) {
        let settled = folded.merged(&mut self.settles);
        let mut live = std::mem::take(&mut self.boundary);
        live.clear();
        live.extend(self.live());
        let boundary = NodeDistances::default().merged(&mut live);
        self.boundary = live;
        (settled, boundary)
    }
}
