//! Synthetic chip databases for tests.

pub use himbaechel_chipdb::chipdb::testutil::{PipRc, SyntheticChipDbBuilder, SyntheticWireRc};
pub use himbaechel_chipdb::chipdb::{RawRecords, TileTypePod, TileWireDataPod};

use super::{ChipDb, Direction, EveryArc, PipArc, RoutingGraph, WireId};

/// Every arc of the node of a wire, for tests that look around one wire.
pub trait Neighbours {
    fn downhill_of(&self, wire: WireId) -> impl Iterator<Item = PipArc> + '_;
    fn uphill_of(&self, wire: WireId) -> impl Iterator<Item = PipArc> + '_;
}

impl Neighbours for RoutingGraph {
    fn downhill_of(&self, wire: WireId) -> impl Iterator<Item = PipArc> + '_ {
        self.expand(Direction::Downhill, self.node(wire), &EveryArc)
    }

    fn uphill_of(&self, wire: WireId) -> impl Iterator<Item = PipArc> + '_ {
        self.expand(Direction::Uphill, self.node(wire), &EveryArc)
    }
}

/// A 2x2 grid of one "LOGIC" tile type: bel "LUT0" (type "LUT6", pins I0 and O), wires
/// "W0" (on I0) and "W1" (on O), one pip W0 -> W1. Speed grade "DEFAULT", fast/slow ps:
/// pip 100/150, node 50/75, LUT6 I0→O 200/300.
pub fn make_test_chipdb() -> ChipDb {
    load(&SyntheticChipDbBuilder::build_minimal(PipRc::default()))
}

/// [`make_test_chipdb`] with one package bonding a pad to each `(tile, bel)` name pair.
pub fn make_test_chipdb_with_pads(pads: &[(&str, &str)]) -> ChipDb {
    load(&SyntheticChipDbBuilder::build_with_pads(pads))
}

/// [`make_test_chipdb`] with the pip W0 -> W1 and the wire W1 timed by `rc`.
pub fn make_test_chipdb_with_wire_rc(rc: SyntheticWireRc) -> ChipDb {
    load(&SyntheticChipDbBuilder::build_with_wire_rc(rc))
}

fn load(bytes: &[u8]) -> ChipDb {
    ChipDb::from_bytes(bytes).expect("a synthetic chip database loads")
}
