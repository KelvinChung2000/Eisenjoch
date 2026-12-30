//! The FASM names of a device, appended to its chip database.
//!
//! The section is an owned model, the same one for reading and writing. An index refers to a
//! list of the same tile type, of the section or of the chip data.

mod check;
mod error;
mod model;
mod read;
mod records;
mod write;

pub(crate) use check::check_wire_names;
pub use error::{FasmSectionError, SiteFault};
pub use model::{
    Bit, Constant, FasmSection, Feature, Lut, LutOutput, Pin, PinDirection, Pip, PipKind, Setting,
    SettingKind, Site, Tile, TileType,
};
pub(crate) use read::SectionReader;

use crate::chipdb::{ChipDb, ChipDbError};
use crate::sections::{with_section, SectionKind};

const SECTION_VERSION: u32 = 2;

/// The bytes of `chipdb` with `section`, which replaces a FASM section that is already there.
/// The result passed every check of the reader, so it loads.
pub fn with_fasm_section(chipdb: &[u8], section: &FasmSection) -> Result<Vec<u8>, ChipDbError> {
    let bytes = with_section(chipdb, SectionKind::Fasm, &write::encode(section)?)?;
    ChipDb::from_bytes(&bytes)?;
    Ok(bytes)
}
