use std::fmt;
use std::ops::Deref;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use himbaechel_chipdb::chipdb as reader;

use super::{
    parse_constids_inc, CellPinRegArcPod, ChipDbError, RegArcInfo, RoutingGraph, TimingValue,
};

/// A chip database that Eisenjoch can place and route on. The reader of the shared file format
/// checks the records of every uarch, and this type checks those that Eisenjoch reads itself.
pub struct ChipDb {
    reader: Arc<reader::ChipDb>,
    /// Built on first use. See [`ChipDb::routing_graph`].
    routing_graph: OnceLock<RoutingGraph>,
}

impl fmt::Debug for ChipDb {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.reader.fmt(f)
    }
}

impl Deref for ChipDb {
    type Target = reader::ChipDb;

    #[inline]
    fn deref(&self) -> &reader::ChipDb {
        &self.reader
    }
}

impl TryFrom<reader::ChipDb> for ChipDb {
    type Error = ChipDbError;

    fn try_from(reader: reader::ChipDb) -> Result<Self, ChipDbError> {
        Arc::new(reader).try_into()
    }
}

/// Shares a database that another reader has loaded, such as the one of a `himbaechel_device::Device`.
impl TryFrom<Arc<reader::ChipDb>> for ChipDb {
    type Error = ChipDbError;

    fn try_from(reader: Arc<reader::ChipDb>) -> Result<Self, ChipDbError> {
        let chipdb = Self {
            reader,
            routing_graph: OnceLock::new(),
        };
        chipdb.check_fabulous()?;
        Ok(chipdb)
    }
}

impl ChipDb {
    /// Load a database, splicing in the `constids.inc` nextpnr compiles in for its uarch, unless a
    /// FASM section has it. A uarch Eisenjoch has no copy for must embed every string.
    pub fn load(path: &Path) -> Result<Self, ChipDbError> {
        reader::ChipDb::load_with_uarch_constids(path, compiled_constids)?.try_into()
    }

    /// [`load`](Self::load) from the bytes of a file.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ChipDbError> {
        reader::ChipDb::from_bytes_with_uarch_constids(bytes, compiled_constids)?.try_into()
    }

    /// Load a database with the uarch's `constids.inc` in file order -- see [`parse_constids_inc`].
    pub fn load_with_known_constids(path: &Path, known: &[String]) -> Result<Self, ChipDbError> {
        reader::ChipDb::load_with_known_constids(path, known)?.try_into()
    }

    /// The nodes of this chipdb and the pips between them, for every walk
    /// over the routing fabric. Built once, on first use, on all cores.
    pub fn routing_graph(&self) -> &RoutingGraph {
        self.routing_graph.get_or_init(|| RoutingGraph::new(self))
    }

    pub fn reg_arc_info(arc: &CellPinRegArcPod) -> RegArcInfo {
        reader::ChipDb::reg_arc_info(arc)
    }

    pub fn reg_arc_clock_to_q(arc: &CellPinRegArcPod) -> TimingValue {
        reader::ChipDb::reg_arc_clock_to_q(arc)
    }
}

/// The `constids.inc` that nextpnr compiles in for `uarch`, or nothing for one that Eisenjoch has
/// no copy for.
pub fn compiled_constids(uarch: &str) -> Vec<String> {
    match uarch {
        "FABulous" => parse_constids_inc(include_str!("fabulous_constids.inc")),
        "xilinx" => parse_constids_inc(include_str!("xilinx_constids.inc")),
        _ => Vec::new(),
    }
}
