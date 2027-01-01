//! Memory-mapped zero-copy chip database reader for nextpnr-himbaechel.

mod access;
mod chip;
mod extra;
mod grid;
mod ids;
mod load;
mod names;
mod pads;
mod pod;
mod records;
mod relptr;
pub(crate) mod relwriter;
mod tiles;
pub(crate) mod validate;
mod version;
mod xilinx;

pub use access::{RegArcInfo, TimingClass, NOTIONAL_PIP_DELAY};
pub use chip::{parse_constids_inc, ChipDb};
pub use grid::Loc;
pub use ids::{BelId, PipId, WireId};
pub use names::{NameError, NameKind, PackageError, PackageSites};
pub use pads::Pad;
pub use pod::{
    BelDataPod, BelPinPod, BelPinRefPod, CellPinCombArcPod, CellPinRegArcPod, CellPinTimingPod,
    CellTimingPod, ChipInfoPartNumbersPod, ChipInfoPod, ChipInfoTailPod, ConstIdDataPod,
    GroupDataPod, NodeRefChunkPod, NodeShapePod, NodeTimingPod, PackageInfoPod, PadInfoPod,
    PartNumberPod, PipDataPod, PipTimingPod, RelNodeRefPod, RelTileWireRefPod, SpeedGradePod,
    TileInstPod, TileRoutingShapePod, TileTypePod, TileWireDataPod, TimingValue, WireToNodePod,
};
pub use records::RawRecords;
pub use relptr::{RelPtr, RelSlice};
pub use relwriter::RelRangeError;
pub use validate::{Fault, FieldPath, PathSegment};
pub use version::FormatVersion;
pub use xilinx::{SiteKey, XilinxSite, XILINX_UARCH};

use crate::device_section::DeviceSectionError;
use crate::fasm_section::FasmSectionError;
use crate::sections::SectionError;

pub const CHIPDB_MAGIC: i32 = 0x00ca7ca7u32 as i32;

#[derive(Debug, thiserror::Error)]
pub enum ChipDbError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("chip database file too small ({size} bytes, minimum {min} bytes)")]
    TooSmall { size: usize, min: usize },
    #[error("chip database magic mismatch: expected 0x{expected:08x}, got 0x{got:08x}")]
    MagicMismatch { expected: u32, got: u32 },
    #[error(
        "the chip database has format version {got}, and this release reads versions {}. \
         Regenerate the chip database with a matching version of nextpnr.",
        FormatVersion::list()
    )]
    VersionMismatch { got: i32 },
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
    Section(#[from] SectionError),
    #[error(transparent)]
    FasmSection(#[from] FasmSectionError),
    #[error(transparent)]
    DeviceSection(#[from] DeviceSectionError),
    #[error(
        "chip database '{chip}' has no device section, which declares what its wires do not show. \
         Add one with `uv run python -m chip_database.{producer} <in.bin> <out.bin>`."
    )]
    NoDeviceSection {
        chip: String,
        producer: &'static str,
    },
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
