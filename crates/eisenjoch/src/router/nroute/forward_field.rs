//! The forward field of one net: the congestion-free distance F from the
//! net's tree to each node, over the downhill arcs of the
//! routing graph inside the net's box, which are its uphill arcs reversed.
//! pi = min(F, cap) is then a consistent potential for a reverse search in that
//! box and a lower bound on the cost of any forward arrival there, so ordering
//! the reverse queue by d + pi keeps every label exact.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use zerocopy::FromZeros;

use crate::chipdb::{NodeId, NodeMap, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::router::search::astar::{arc_cost, PathCost};

use super::cost_to_go::{FloorPenalty, UNREACHABLE};
use super::costs::DelayWeight;

/// `(distance, node)` packed so that integer order is the Dijkstra pop order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FieldEntry(u64);

impl FieldEntry {
    fn new(distance: DelayT, node: NodeId) -> Self {
        let distance = u32::try_from(distance).expect("a field distance is non-negative");
        Self((u64::from(distance) << 32) | u64::from(node.raw()))
    }

    fn distance(self) -> DelayT {
        (self.0 >> 32) as DelayT
    }

    fn node(self) -> NodeId {
        NodeId::from_raw(self.0 as u32)
    }
}

/// The distance of one node, and whether the net's tree holds it.
#[derive(Clone, Copy, FromZeros)]
struct FieldLabel(u32);

impl FieldLabel {
    const SEED: u32 = 1 << 31;

    fn new(distance: DelayT, seed: bool) -> Self {
        let distance = u32::try_from(distance).expect("a field distance is non-negative");
        Self(distance | if seed { Self::SEED } else { 0 })
    }

    #[inline]
    fn distance(self) -> DelayT {
        (self.0 & !Self::SEED) as DelayT
    }

    #[inline]
    fn is_seed(self) -> bool {
        self.0 & Self::SEED != 0
    }
}

/// The distance of every node one field has reached, and the queue of
/// distances not yet relaxed.
#[derive(Default)]
struct FieldScratch {
    labels: NodeMap<FieldLabel>,
    queue: BinaryHeap<Reverse<FieldEntry>>,
}

enum FieldSlot {
    Unallocated,
    Idle(Box<FieldScratch>),
    Lent,
}

thread_local! {
    static FIELD: RefCell<FieldSlot> = const { RefCell::new(FieldSlot::Unallocated) };
}

impl FieldScratch {
    /// This thread's scratch for `nodes` nodes, every label forgotten.
    /// Panics while another field on this thread holds it.
    fn lend(nodes: usize) -> Box<Self> {
        let mut scratch =
            FIELD.with_borrow_mut(|slot| match std::mem::replace(slot, FieldSlot::Lent) {
                FieldSlot::Lent => panic!("one forward field per thread holds the scratch"),
                FieldSlot::Idle(scratch) => scratch,
                FieldSlot::Unallocated => Box::default(),
            });
        scratch.queue.clear();
        scratch.labels.reset(nodes);
        scratch
    }

    fn give_back(self: Box<Self>) {
        FIELD.with_borrow_mut(|slot| {
            assert!(
                matches!(slot, FieldSlot::Lent),
                "the field scratch comes back to the thread that lent it"
            );
            *slot = FieldSlot::Idle(self);
        });
    }

    #[inline]
    fn get(&self, node: NodeId) -> Option<DelayT> {
        self.labels.get(node).map(|label| label.distance())
    }

    #[inline]
    fn is_seed(&self, node: NodeId) -> bool {
        self.labels.get(node).is_some_and(|label| label.is_seed())
    }

    /// Mark `node` as a tree wire the net reaches for `distance`. False when
    /// it already was one.
    fn seed(&mut self, node: NodeId, distance: DelayT) -> bool {
        if self.is_seed(node) {
            return false;
        }
        self.offer(node, distance);
        let label = self.get(node).expect("the offer labelled the node");
        self.labels.insert(node, FieldLabel::new(label, true));
        true
    }

    /// Lower the label of `node` to `distance` and queue it, unless it is
    /// already that low.
    #[inline]
    fn offer(&mut self, node: NodeId, distance: DelayT) -> bool {
        if self.get(node).is_some_and(|label| label <= distance) {
            return false;
        }
        let label = FieldLabel::new(distance, self.is_seed(node));
        self.labels.insert(node, label);
        self.queue.push(Reverse(FieldEntry::new(distance, node)));
        true
    }
}

/// Which wires a net's tree holds and the delay to each, as a sum of mixes.
/// Two trees share a stamp with a chance near 2^-64.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeStamp(u64);

impl TreeStamp {
    fn add(&mut self, node: NodeId, delay: PathCost) {
        let wire = (delay as u64).rotate_left(32) ^ u64::from(node.raw());
        let mut mixed = wire.wrapping_add(0x9E37_79B9_7F4A_7C15);
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        self.0 = self.0.wrapping_add(mixed ^ (mixed >> 31));
    }
}

/// F for one net while it routes. A label is an upper bound on F, and F
/// itself below the level of the last settle. A tree wire joins through
/// [`Self::grow`] at what leaving it costs, and its decreases wait for a settle.
pub struct ForwardField {
    bbox: BoundingBox,
    weight: DelayWeight,
    floor_penalty: FloorPenalty,
    seeds: usize,
    tree: TreeStamp,
    exact_below: DelayT,
    /// Nodes this field may still settle to raise its level.
    credit: usize,
    scratch: Option<Box<FieldScratch>>,
    settles: usize,
}

impl Drop for ForwardField {
    fn drop(&mut self) {
        if let Some(scratch) = self.scratch.take() {
            scratch.give_back();
        }
    }
}

impl ForwardField {
    /// An empty field over `bbox` that may settle `credit` nodes, and one more for
    /// each [`Self::earn`]. Panics while another field on this thread lives.
    pub fn new(
        ctx: &Context,
        bbox: BoundingBox,
        floor_penalty: FloorPenalty,
        credit: usize,
    ) -> Self {
        Self {
            bbox,
            weight: DelayWeight::UNIT,
            floor_penalty,
            seeds: 0,
            tree: TreeStamp::default(),
            exact_below: 0,
            credit,
            scratch: Some(FieldScratch::lend(ctx.chipdb().routing_graph().nodes())),
            settles: 0,
        }
    }

    /// Restart from `tree` with every pip delay scaled by `weight`, unless
    /// the field already has that weight.
    pub fn fit_weight(
        &mut self,
        ctx: &Context,
        weight: DelayWeight,
        tree: impl IntoIterator<Item = (WireId, PathCost)>,
    ) {
        if self.weight == weight {
            return;
        }
        self.weight = weight;
        self.seeds = 0;
        self.tree = TreeStamp::default();
        self.scratch
            .take()
            .expect("a live field holds its scratch")
            .give_back();
        self.scratch = Some(FieldScratch::lend(ctx.chipdb().routing_graph().nodes()));
        self.grow(ctx, tree);
    }

    pub fn bbox(&self) -> &BoundingBox {
        &self.bbox
    }

    /// Distinct tree wires the field holds.
    pub fn seeds(&self) -> usize {
        self.seeds
    }

    pub fn tree(&self) -> TreeStamp {
        self.tree
    }

    pub fn settles(&self) -> usize {
        self.settles
    }

    /// The label of `node`: an upper bound on F(node), equal to it when it
    /// lies below the level the field is settled to.
    #[inline]
    pub fn label(&self, node: NodeId) -> Option<DelayT> {
        self.scratch
            .as_deref()
            .expect("a live field holds its scratch")
            .get(node)
    }

    /// Whether `node` is a tree wire.
    #[inline]
    pub fn is_seed(&self, node: NodeId) -> bool {
        self.scratch
            .as_deref()
            .expect("a live field holds its scratch")
            .is_seed(node)
    }

    /// Add canonical tree wires, each with the delay cost from the net's source
    /// that a connection leaving it pays. No label is F again until the next settle.
    pub fn grow(&mut self, ctx: &Context, tree: impl IntoIterator<Item = (WireId, PathCost)>) {
        let shared = self.weight.of_shared_delay();
        let graph = ctx.chipdb().routing_graph();
        let scratch = self
            .scratch
            .as_deref_mut()
            .expect("a live field holds its scratch");
        for (wire, delay) in tree {
            let node = graph.node(wire);
            let distance = (delay as f64 * shared).min(f64::from(UNREACHABLE)) as DelayT;
            if scratch.seed(node, distance) {
                self.seeds += 1;
                self.tree.add(node, delay);
            }
        }
        self.exact_below = 0;
    }

    /// Settle every node with F below `cap`, whatever the credit.
    pub fn settle_below(&mut self, ctx: &Context, cap: DelayT) {
        if cap > self.exact_below {
            while self
                .least_queued()
                .is_some_and(|entry| entry.distance() < cap)
            {
                self.settle_least(ctx);
            }
            self.exact_below = cap;
        }
    }

    /// Pay for one more settle here, as the reverse search made one.
    pub fn earn(&mut self) {
        self.credit += 1;
    }

    /// Settle at most `step` nodes on credit, up to F = `limit`, calling `settled`
    /// with each node and its F. Every label below the level this returns is F. An
    /// exhausted field keeps its level, as no node it missed has an F to bound.
    pub fn advance(
        &mut self,
        ctx: &Context,
        step: usize,
        limit: DelayT,
        mut settled: impl FnMut(NodeId, DelayT),
    ) -> DelayT {
        let mut left = step.min(self.credit);
        self.credit -= left;
        while self.exact_below < limit {
            let Some(least) = self.least_queued() else {
                break;
            };
            self.exact_below = self.exact_below.max(least.distance().min(limit));
            if left == 0 || self.exact_below == limit {
                break;
            }
            let entry = self.settle_least(ctx);
            left -= 1;
            settled(entry.node(), entry.distance());
        }
        self.credit += left;
        self.exact_below
    }

    /// The least live entry of the queue, dropping stale ones on the way.
    fn least_queued(&mut self) -> Option<FieldEntry> {
        let scratch = self
            .scratch
            .as_deref_mut()
            .expect("a live field holds its scratch");
        while let Some(&Reverse(entry)) = scratch.queue.peek() {
            if scratch.get(entry.node()) == Some(entry.distance()) {
                return Some(entry);
            }
            scratch.queue.pop();
        }
        None
    }

    /// Settle the least live entry, which [`Self::least_queued`] has found.
    fn settle_least(&mut self, ctx: &Context) -> FieldEntry {
        let graph = ctx.chipdb().routing_graph();
        let scratch = self
            .scratch
            .as_deref_mut()
            .expect("a live field holds its scratch");
        let Reverse(entry) = scratch.queue.pop().expect("the queue holds a live entry");
        self.settles += 1;
        let arrival = entry.distance() + self.floor_penalty.get();
        for arcs in graph.downhill(entry.node()) {
            let (x, y) = arcs.tile_xy();
            if !self.bbox.contains(x, y) {
                continue;
            }
            for arc in arcs.iter() {
                let distance = arrival + self.weight.scale_cost(arc_cost(ctx, &arc));
                scratch.offer(arc.node, distance);
            }
        }
        entry
    }
}
