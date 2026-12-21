//! The uphill arcs of every routing node, for the reverse cost-to-go search.

use crate::chipdb::{FlatWire, PipDataPod, TileWireDataPod};
use crate::common::DelayT;
use crate::metrics::BoundingBox;

use super::node_arcs::{ArcSide, NodeArcs};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ReverseArc {
    source: FlatWire,
    cost: DelayT,
}

/// The pips driving a node, each kept as its source node and cost.
pub struct Uphill;

impl ArcSide for Uphill {
    type Arc = ReverseArc;

    const UNFILLED: ReverseArc = ReverseArc {
        source: FlatWire::from_raw(0),
        cost: 0,
    };

    fn pips(wire: &TileWireDataPod) -> &[i32] {
        wire.pips_uphill.get()
    }

    fn arc(data: &PipDataPod, nodes: &[FlatWire], cost: DelayT) -> ReverseArc {
        let source = usize::try_from(data.src_wire).expect("a wire index is non-negative");
        ReverseArc {
            source: nodes[source],
            cost,
        }
    }
}

/// Every pip driving a canonical node.
pub type ReverseArcs = NodeArcs<Uphill>;

impl ReverseArcs {
    /// Call `relax` with the source and cost of every arc into `node` whose
    /// pip lies in `bbox`.
    #[inline]
    pub fn for_each_uphill(
        &self,
        node: FlatWire,
        bbox: &BoundingBox,
        mut relax: impl FnMut(FlatWire, DelayT),
    ) {
        self.for_each_in_box(node, bbox, |arc| relax(arc.source, arc.cost));
    }
}
