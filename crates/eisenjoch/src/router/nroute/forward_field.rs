//! The forward field of one net: the congestion-free distance F from the
//! net's tree to each node, over the arcs of [`ReverseArcs`](super::reverse_arcs::ReverseArcs)
//! inside the net's box. pi = min(F, cap) is then a consistent potential for a
//! reverse search in that box and a lower bound on the cost of any forward
//! arrival there, so ordering the reverse queue by d + pi keeps every label exact.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::chipdb::{FlatWire, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::router::search::astar::default_pip_cost;

use super::cost_to_go::FloorPenalty;

/// The reverse search's cap grows to this fraction of its least key.
pub const CAP_DIVISOR: DelayT = 4;

/// `(distance, node)` packed so that integer order is the Dijkstra pop order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct FieldEntry(u64);

impl FieldEntry {
    fn new(distance: DelayT, node: FlatWire) -> Self {
        let distance = u32::try_from(distance).expect("a field distance is non-negative");
        Self((u64::from(distance) << 32) | u64::from(node.raw()))
    }

    fn distance(self) -> DelayT {
        (self.0 >> 32) as DelayT
    }

    fn node(self) -> FlatWire {
        FlatWire::from_raw(self.0 as u32)
    }
}

/// One distance slot per flat wire, stamped with the epoch that wrote it,
/// and the queue of distances not yet relaxed.
struct FieldScratch {
    epoch: u32,
    stamped: Box<[u64]>,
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
    /// This thread's scratch for `nodes` flat wires, every label forgotten.
    /// Panics while another field on this thread holds it.
    fn lend(nodes: usize) -> Box<Self> {
        let mut scratch =
            FIELD.with_borrow_mut(|slot| match std::mem::replace(slot, FieldSlot::Lent) {
                FieldSlot::Lent => panic!("one forward field per thread holds the scratch"),
                FieldSlot::Idle(scratch) if scratch.stamped.len() == nodes => scratch,
                FieldSlot::Idle(_) | FieldSlot::Unallocated => Box::new(Self {
                    epoch: 0,
                    stamped: vec![0; nodes].into_boxed_slice(),
                    queue: BinaryHeap::new(),
                }),
            });
        scratch.queue.clear();
        scratch.epoch = scratch.epoch.wrapping_add(1);
        if scratch.epoch == 0 {
            scratch.stamped.fill(0);
            scratch.epoch = 1;
        }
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
    fn get(&self, node: FlatWire) -> Option<DelayT> {
        let stamped = self.stamped[node.index()];
        ((stamped >> 32) as u32 == self.epoch).then_some(stamped as u32 as DelayT)
    }

    /// Lower the label of `node` to `distance` and queue it, unless it is
    /// already that low.
    #[inline]
    fn offer(&mut self, node: FlatWire, distance: DelayT) -> bool {
        if self.get(node).is_some_and(|label| label <= distance) {
            return false;
        }
        let distance32 = u32::try_from(distance).expect("a field distance is non-negative");
        self.stamped[node.index()] = (u64::from(self.epoch) << 32) | u64::from(distance32);
        self.queue.push(Reverse(FieldEntry::new(distance, node)));
        true
    }
}

/// F for one net while it routes. A label is an upper bound on F, and F
/// itself below the level of the last [`Self::settle_below`]. A tree wire
/// joins at 0 through [`Self::grow`], whose decreases wait for the next settle.
pub struct ForwardField {
    bbox: BoundingBox,
    floor_penalty: FloorPenalty,
    seeds: usize,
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
            floor_penalty,
            seeds: 0,
            exact_below: 0,
            scratch: Some(FieldScratch::lend(ctx.chipdb().flat_wires().len())),
            #[cfg(feature = "router-profile")]
            settles: 0,
        }
    }

    pub fn bbox(&self) -> &BoundingBox {
        &self.bbox
    }

    /// Distinct tree wires the field holds at 0.
    pub fn seeds(&self) -> usize {
        self.seeds
    }

    #[cfg(feature = "router-profile")]
    pub fn settles(&self) -> u64 {
        self.settles
    }

    /// The label of `node`: an upper bound on F(node), equal to it when it
    /// lies below the level the field is settled to.
    #[inline]
    pub fn label(&self, node: FlatWire) -> Option<DelayT> {
        self.scratch
            .as_deref()
            .expect("a live field holds its scratch")
            .get(node)
    }

    /// Add canonical tree wires at distance 0. No label is F again until
    /// the next [`Self::settle_below`].
    pub fn grow(&mut self, ctx: &Context, wires: impl IntoIterator<Item = WireId>) {
        let flat_wires = ctx.chipdb().flat_wires();
        let scratch = self
            .scratch
            .as_deref_mut()
            .expect("a live field holds its scratch");
        for wire in wires {
            if scratch.offer(flat_wires.flat(wire), 0) {
                self.seeds += 1;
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
        settled: impl FnMut(FlatWire, DelayT),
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
        mut settled: impl FnMut(FlatWire, DelayT),
    ) {
        let chipdb = ctx.chipdb();
        let flat_wires = chipdb.flat_wires();
        let floor = self.floor_penalty.get();
        let bbox = self.bbox;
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
            chipdb.pips_downhill_cb(flat_wires.wire(entry.node()), |pip| {
                let (x, y) = chipdb.tile_xy(pip.tile());
                if !bbox.contains(x, y) {
                    return;
                }
                let next = flat_wires.flat(chipdb.canonical_wire(chipdb.pip_dst_tile_wire(pip)));
                scratch.offer(next, arrival + default_pip_cost(ctx, pip));
            });
        }
    }
}
