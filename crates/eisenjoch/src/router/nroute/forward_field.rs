//! The forward field of one net: the congestion-free distance F from the
//! net's tree to each node, over the downhill arcs of the
//! routing graph inside the net's box, which are its uphill arcs reversed.
//! pi = min(F, cap) is then a consistent potential for a reverse search in that
//! box and a lower bound on the cost of any forward arrival there, so ordering
//! the reverse queue by d + pi keeps every label exact.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::chipdb::{NodeId, NodeMap, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::router::search::astar::arc_cost;

use super::cost_to_go::FloorPenalty;
use super::DelayWeight;

/// The reverse search's cap grows to this fraction of its least key.
pub const CAP_DIVISOR: DelayT = 4;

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

/// The distance of every node one field has reached, and the queue of
/// distances not yet relaxed.
#[derive(Default)]
struct FieldScratch {
    labels: NodeMap<u32>,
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
        self.labels.get(node).map(|&distance| distance as DelayT)
    }

    /// Lower the label of `node` to `distance` and queue it, unless it is
    /// already that low.
    #[inline]
    fn offer(&mut self, node: NodeId, distance: DelayT) -> bool {
        if self.get(node).is_some_and(|label| label <= distance) {
            return false;
        }
        let distance32 = u32::try_from(distance).expect("a field distance is non-negative");
        self.labels.insert(node, distance32);
        self.queue.push(Reverse(FieldEntry::new(distance, node)));
        true
    }
}

/// Which wires a net's tree holds, as the sum of their mixed node numbers.
/// Two trees share a stamp with a chance near 2^-64.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeStamp(u64);

impl TreeStamp {
    fn add(&mut self, node: NodeId) {
        let mut mixed = u64::from(node.raw()).wrapping_add(0x9E37_79B9_7F4A_7C15);
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        self.0 = self.0.wrapping_add(mixed ^ (mixed >> 31));
    }
}

/// F for one net while it routes. A label is an upper bound on F, and F
/// itself below the level of the last [`Self::settle_below`]. A tree wire
/// joins at 0 through [`Self::grow`], whose decreases wait for the next settle.
pub struct ForwardField {
    bbox: BoundingBox,
    weight: DelayWeight,
    floor_penalty: FloorPenalty,
    seeds: usize,
    tree: TreeStamp,
    exact_below: DelayT,
    scratch: Option<Box<FieldScratch>>,
    #[cfg(feature = "router-profile")]
    settles: u64,
}

impl Drop for ForwardField {
    fn drop(&mut self) {
        if let Some(scratch) = self.scratch.take() {
            scratch.give_back();
        }
    }
}

impl ForwardField {
    /// An empty field over `bbox`. Panics while another field on this thread lives.
    pub fn new(ctx: &Context, bbox: BoundingBox, floor_penalty: FloorPenalty) -> Self {
        Self {
            bbox,
            weight: DelayWeight::UNIT,
            floor_penalty,
            seeds: 0,
            tree: TreeStamp::default(),
            exact_below: 0,
            scratch: Some(FieldScratch::lend(ctx.chipdb().routing_graph().nodes())),
            #[cfg(feature = "router-profile")]
            settles: 0,
        }
    }

    /// Restart from `tree` with every pip delay scaled by `weight`, unless
    /// the field already has that weight.
    pub fn fit_weight(
        &mut self,
        ctx: &Context,
        weight: DelayWeight,
        tree: impl IntoIterator<Item = WireId>,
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

    /// Distinct tree wires the field holds at 0.
    pub fn seeds(&self) -> usize {
        self.seeds
    }

    pub fn tree(&self) -> TreeStamp {
        self.tree
    }

    #[cfg(feature = "router-profile")]
    pub fn settles(&self) -> u64 {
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

    /// Whether `node` is a tree wire. No other node lies at 0, since every
    /// arc costs at least 1.
    #[inline]
    pub fn is_seed(&self, node: NodeId) -> bool {
        self.label(node) == Some(0)
    }

    /// Add canonical tree wires at distance 0. No label is F again until
    /// the next [`Self::settle_below`].
    pub fn grow(&mut self, ctx: &Context, wires: impl IntoIterator<Item = WireId>) {
        let graph = ctx.chipdb().routing_graph();
        let scratch = self
            .scratch
            .as_deref_mut()
            .expect("a live field holds its scratch");
        for wire in wires {
            let node = graph.node(wire);
            if scratch.offer(node, 0) {
                self.seeds += 1;
                self.tree.add(node);
            }
        }
        self.exact_below = 0;
    }

    /// Settle every node with F below `cap`, calling `settled` with each node
    /// and F that this call settles. Every label below `cap` is then F.
    pub fn settle_below(
        &mut self,
        ctx: &Context,
        cap: DelayT,
        settled: impl FnMut(NodeId, DelayT),
    ) {
        if cap > self.exact_below {
            self.relax_below(ctx, cap, settled);
            self.exact_below = cap;
        }
    }

    fn relax_below(
        &mut self,
        ctx: &Context,
        limit: DelayT,
        mut settled: impl FnMut(NodeId, DelayT),
    ) {
        let graph = ctx.chipdb().routing_graph();
        let floor = self.floor_penalty.get();
        let bbox = self.bbox;
        let weight = self.weight;
        let scratch = self
            .scratch
            .as_deref_mut()
            .expect("a live field holds its scratch");
        while let Some(&Reverse(entry)) = scratch.queue.peek() {
            if entry.distance() >= limit {
                break;
            }
            scratch.queue.pop();
            if scratch.get(entry.node()) != Some(entry.distance()) {
                continue;
            }
            #[cfg(feature = "router-profile")]
            {
                self.settles += 1;
            }
            settled(entry.node(), entry.distance());
            let arrival = entry.distance() + floor;
            for arcs in graph.downhill(entry.node()) {
                let (x, y) = arcs.tile_xy();
                if !bbox.contains(x, y) {
                    continue;
                }
                for arc in arcs.iter() {
                    let distance = arrival + weight.scale_cost(arc_cost(ctx, &arc));
                    scratch.offer(arc.node, distance);
                }
            }
        }
    }
}
