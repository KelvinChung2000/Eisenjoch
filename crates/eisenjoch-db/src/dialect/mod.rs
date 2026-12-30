//! The `pnr` dialect of MLIR: a netlist, its placement and its routing in the generic text form.
//! This module needs no MLIR library. [`DEFINITION`] lets `mlir-opt --irdl-file` check and
//! transform the same files.

mod netlist;
mod read;
mod syntax;
mod write;

pub use read::{from_mlir, OpFault, ReadError};
pub use syntax::SyntaxError;
pub use write::{to_mlir, WriteError};

/// The IRDL definition of the dialect.
pub const DEFINITION: &str = include_str!("pnr.irdl.mlir");

const SYM: &str = "sym";
const ATTRIBUTES: &str = "attributes";
const STRENGTH: &str = "strength";
