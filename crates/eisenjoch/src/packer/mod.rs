//! Packs Yosys cells into BEL-ready cells: constants and IO first, then chipdb
//! packing rules checked against shared wires and site capacity.

mod bel_netlist;
#[cfg(test)]
mod bel_netlist_tests;
pub mod carry_outputs;
pub mod cgra;
mod clusters;
mod connections;
pub mod fabulous;
pub mod helpers;
pub mod linked;
pub mod passes;
mod pipeline;
pub mod rules;
pub mod site_joins;
pub mod tagger;

pub use pipeline::{pack, pack_default, pack_default_with, restore_packed_rules};

use std::num::NonZeroU32;

use crate::chipdb::PackageError;
use crate::context::{ContextLayoutError, MissingTimingVariant};
use crate::plugin::PluginError;

/// The nets that every constant pin joins.
pub const GND_NET: &str = "$PACKER_GND_NET";
pub const VCC_NET: &str = "$PACKER_VCC_NET";

/// Choices the built-in packer takes from the flow.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PackOptions {
    /// The initiation interval of a multi-context FABulous fabric's modulo
    /// schedule. `None` takes `max(ceil(cells / real BELs), 1)`.
    pub min_ii: Option<NonZeroU32>,
}

#[derive(Debug, thiserror::Error)]
pub enum PackerError {
    #[error("Packer error: {0}")]
    Generic(String),

    #[error("Unsupported cell type: {0}")]
    UnsupportedCellType(String),

    #[error("{0}")]
    Plugin(#[from] PluginError),

    /// A cell bound or pinned to a BEL that cannot hold it after packing.
    #[error("Cell {cell} cannot take BEL {bel}: {fault}")]
    IllegalBinding {
        cell: String,
        bel: String,
        fault: BindingFault,
    },

    #[error("Top-level port {port}: {fault}")]
    TopLevelPort { port: String, fault: PadFault },

    #[error("Carry chain at cell {cell}: {fault}")]
    CarryChain { cell: String, fault: CarryFault },

    #[error(
        "Cell {cell} fits the BEL types `{types}`, and the device has none of them. Synthesise \
         the design for the family of the device, whose technology maps each cell to a BEL"
    )]
    NoBelType { cell: String, types: String },

    #[error(
        "Port {port} of cell {cell} takes its signal only from {sources} beside it, but {driver} \
         drives it. Put a cell with the attribute FEED_THROUGH before the port in the BEL map of \
         the technology"
    )]
    DedicatedPin {
        cell: String,
        port: String,
        driver: String,
        sources: String,
    },

    #[error("Dedicated wires hold {cells} cells at cell {cell} together. {fault}")]
    Cluster {
        cell: String,
        cells: usize,
        fault: ClusterFault,
    },

    #[error("The chip database has the packages {0}, which bond different pads. Name one of them")]
    ChoosePackage(String),

    #[error(transparent)]
    Package(#[from] PackageError),

    #[error(transparent)]
    TimingVariant(#[from] MissingTimingVariant),

    #[error(transparent)]
    ContextLayout(#[from] ContextLayoutError),

    #[error(
        "Cell {cell} port {port} has no pin on BEL type {bel_type}. Synthesise the design \
         against the techmap of this fabric"
    )]
    MissingBelPin {
        cell: String,
        port: String,
        bel_type: String,
    },

    #[error(
        "The FABulous chipdb has no chip extra data, so its context count is unknown. \
         Regenerate it with the FABulous chipdb generator"
    )]
    NoChipExtraData,
}

/// Why no part of the device holds a cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ClusterFault {
    #[error("The device has no place where these wires connect all of them. Split the chain")]
    NoPlace,
    #[error("The rules of the site refuse them in each place. Check the BEL map of the technology for pins that need the same wire")]
    Refused,
}

/// Why the fabric's dedicated Co -> Ci wiring cannot carry a chain.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CarryFault {
    #[error("Co drives {0}, but Co reaches only the next LC's Ci. Bring a carry out through a LUT input, as Yosys arith_map does")]
    CoLeavesChain(String),
    #[error("Ci is driven by {0}, but only the preceding LC's Co reaches Ci. Start the chain with an LC that forms the carry-in from I1 and I2, as Yosys arith_map's carry_statrt does")]
    CiNotFromCarry(String),
    #[error("the Co -> Ci chain closes on itself")]
    Loop,
    #[error("the cell requests BEL {0}, but a carry chain is placed as one macro. Remove the BEL attribute from every chain member")]
    Pinned(String),
    #[error("the chain has {len} LCs, but LC slot z={z} has no dedicated Co -> Ci successor in the chipdb. Split the adder")]
    TooLong { len: usize, z: i32 },
    #[error("no FABULOUS_LC Co reaches another LC's Ci through dedicated wires in the chipdb")]
    NoCarryWiring,
    #[error("LC BELs {first} and {second} share a slot but step to their Co -> Ci successors by different offsets, which one cluster offset per slot cannot express")]
    IrregularStep { first: String, second: String },
    #[error("the Co of LC BEL {bel} reaches the Ci of {count} LCs through dedicated wires")]
    AmbiguousSuccessor { bel: String, count: usize },
}

/// Why a top-level port does not reach exactly one IO cell through its PAD port.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PadFault {
    #[error("it connects to {0}, which is not a PAD port")]
    NotPad(String),
    #[error("it connects to the PAD ports of both {0} and {1}")]
    TwoPads(String, String),
    #[error("no IO cell connects to it through a PAD port. Run iopadmap in Yosys")]
    NoPad,
}

/// Why a cell's BEL binding cannot hold after packing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BindingFault {
    #[error("the BEL has type {bel_type}, but the cell packs to {packed_type}")]
    TypeMismatch {
        bel_type: String,
        packed_type: String,
    },
    #[error("the cell is already bound to {0}")]
    AlreadyBound(String),
    #[error("cell {0} holds it")]
    Occupied(String),
}
