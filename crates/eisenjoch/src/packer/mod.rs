//! Packs Yosys cells into BEL-ready cells: constants and IO first, then clusters from the
//! dedicated wires of the chip database, checked by the validity rules of the device.

mod bel_netlist;
#[cfg(test)]
mod bel_netlist_tests;
mod bel_pins;
mod bel_requests;
mod clusters;
mod connections;
pub mod helpers;
mod logic_cells;
pub mod passes;
mod pipeline;
mod ports;

pub use bel_pins::name_ports_as_pins;
pub use pipeline::{pack, pack_default, pack_default_with, restore_packed_rules};
pub(crate) use ports::pad_peer;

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
    /// The initiation interval of a multi-context fabric's modulo schedule.
    /// `None` takes `max(ceil(cells / BELs of one context), 1)`.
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

    #[error(
        "Port {port} of cell {cell} reaches only the cells beside it by dedicated wires, but it \
         also drives {user}. Bring the signal out through the general output of a cell"
    )]
    DedicatedOutput {
        cell: String,
        port: String,
        user: String,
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
}

/// Why no part of the device holds a cluster.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClusterFault {
    #[error("The device has no place where these wires connect all of them. Split the chain")]
    NoPlace,
    #[error("The rules of the site refuse them in each place. Check the BEL map of the technology for pins that need the same wire")]
    Refused,
    #[error("Cell {cell} requests BEL {bel}, but the cells are placed as one macro. Remove the BEL attribute from each of them")]
    Placed { cell: String, bel: String },
}

/// Why a top-level port does not reach the pad of exactly one IO cell.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PadFault {
    #[error("it connects to {0}, which is not the pad of an IO cell")]
    NotPad(String),
    #[error("it connects to the pads of both {0} and {1}")]
    TwoPads(String, String),
    #[error("it connects to the pad of no IO cell. Run iopadmap in Yosys")]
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
