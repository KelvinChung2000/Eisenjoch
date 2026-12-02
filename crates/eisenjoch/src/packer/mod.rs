//! Packs Yosys cells into BEL-ready cells. [`pack`] runs a plugin when given
//! one, else the chipdb-driven packer: constants and IO first, then chipdb
//! packing rules checked against shared wires and site capacity.

pub mod extractor;
pub mod fabulous;
pub mod helpers;
pub mod passes;
pub mod pipeline;
pub mod rules;
pub mod tagger;
pub mod validator;

pub use pipeline::{pack, pack_default};

use crate::plugin::PluginError;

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
