//! The downhill arcs of every routing node, for the forward field.

use crate::chipdb::{FlatWire, PipDataPod, TileWireDataPod};
use crate::common::DelayT;
use crate::metrics::BoundingBox;

use super::node_arcs::{ArcSide, NodeArcs};

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct DownhillArc {
    target: FlatWire,
    cost: DelayT,
}

/// The pips a node drives, each kept as its target node and cost.
pub struct Downhill;

impl ArcSide for Downhill {
    type Arc = DownhillArc;

    const UNFILLED: DownhillArc = DownhillArc {
        target: FlatWire::from_raw(0),
        cost: 0,
    };

    fn pips(wire: &TileWireDataPod) -> &[i32] {
        wire.pips_downhill.get()
    }

    fn arc(data: &PipDataPod, nodes: &[FlatWire], cost: DelayT) -> DownhillArc {
        let target = usize::try_from(data.dst_wire).expect("a wire index is non-negative");
        DownhillArc {
            target: nodes[target],
            cost,
        }
    }
}

/// Every pip a canonical node drives.
pub type DownhillArcs = NodeArcs<Downhill>;

impl DownhillArcs {
    /// Call `relax` with the target and cost of every arc out of `node` whose
    /// pip lies in `bbox`.
    #[inline]
    pub fn for_each_downhill(
        &self,
        node: FlatWire,
        bbox: &BoundingBox,
        mut relax: impl FnMut(FlatWire, DelayT),
    ) {
        self.for_each_in_box(node, bbox, |arc| relax(arc.target, arc.cost));
    }
}
