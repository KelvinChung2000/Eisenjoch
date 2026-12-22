//! Memory-mapped zero-copy chip database reader for nextpnr-himbaechel.

mod access;
mod chip;
mod grid;
mod ids;
mod load;
mod names;
mod pod;
mod relptr;
pub(crate) mod relwriter;
pub(crate) mod validate;

pub use access::{RegArcInfo, NOTIONAL_PIP_DELAY};
pub use chip::{parse_constids_inc, ChipDb};
pub use grid::Loc;
pub use ids::{
    BelId, DenseWire, DenseWires, FlatPip, FlatPips, FlatWire, FlatWires, PipId, WireId,
};
pub use names::{NameError, NameKind, PackageError, PackageSites};
pub use pod::*;
pub use relptr::{RelPtr, RelSlice};
pub use relwriter::RelRangeError;
pub use validate::{Fault, FieldPath, PathSegment};

use std::ops::RangeInclusive;

use crate::fasm_section::FasmSectionError;

pub const CHIPDB_MAGIC: i32 = 0x00ca7ca7u32 as i32;
/// The format versions that the reader accepts. They have the same layout.
pub const CHIPDB_VERSIONS: RangeInclusive<i32> = 6..=7;

#[derive(Debug, thiserror::Error)]
pub enum ChipDbError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("chip database file too small ({size} bytes, minimum {min} bytes)")]
    TooSmall { size: usize, min: usize },
    #[error("chip database magic mismatch: expected 0x{expected:08x}, got 0x{got:08x}")]
    MagicMismatch { expected: u32, got: u32 },
    #[error(
        "the chip database has format version {got}, and this release reads versions {} to {}. \
         Regenerate the chip database with a matching version of nextpnr.",
        supported.start(),
        supported.end()
    )]
    VersionMismatch {
        supported: RangeInclusive<i32>,
        got: i32,
    },
    #[error("chip database malformed at {field} (byte offset {offset}): {fault:?}")]
    Malformed {
        field: FieldPath,
        offset: usize,
        fault: Fault,
    },
    #[error(
        "chip database expects {db_count} compiled-in constids but {supplied} were supplied; \
         load with the uarch's constids.inc (or none, for a database built with known_id_count=0), \
         or put its entries in the known IDs of the FASM section"
    )]
    KnownConstidMismatch {
        db_count: i32,
        supplied: i32,
        has_fasm_section: bool,
    },
    #[error(
        "the supplied constids and the known IDs of the FASM section differ from id {id} on. \
         Load the chip database without known constids, or regenerate its FASM section."
    )]
    KnownConstidConflict { id: usize },
    #[error(transparent)]
    FasmSection(#[from] FasmSectionError),
}

#[macro_export]
macro_rules! read_packed {
    ($base:expr, $field:ident) => {
        std::ptr::read_unaligned(std::ptr::addr_of!((*std::ptr::addr_of!($base)).$field))
    };
}

#[cfg(feature = "test-utils")]
pub mod fabric;
#[cfg(feature = "test-utils")]
pub mod testutil;
