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

use std::ops::Range;

pub(crate) use check::check_wire_names;
pub use error::{FasmSectionError, SiteFault};
pub use model::{
    Bit, Constant, FasmSection, Feature, Lut, LutOutput, Pin, PinDirection, Pip, PipKind, Setting,
    SettingKind, Site, Tile, TileType,
};
pub(crate) use read::SectionReader;

use crate::chipdb::{ChipDb, ChipDbError};

const TRAILER_MAGIC: &[u8; 8] = b"FASMSECT";
const SECTION_ALIGN: usize = 8;
const SECTION_VERSION: u32 = 2;

/// The bytes of `chipdb` with `section`, which replaces a section that is already there.
/// The result passed every check of the reader, so it loads.
pub fn with_fasm_section(chipdb: &[u8], section: &FasmSection) -> Result<Vec<u8>, ChipDbError> {
    let chip_data = chip_data(chipdb)?;
    let bytes = write::encode(chip_data, section)?;
    ChipDb::from_bytes(&bytes)?;
    Ok(bytes)
}

/// The bytes of `file` without its FASM section.
pub(crate) fn chip_data(file: &[u8]) -> Result<&[u8], FasmSectionError> {
    Ok(match locate(file)? {
        Some(section) => &file[..section.start],
        None => file,
    })
}

pub(crate) fn locate(file: &[u8]) -> Result<Option<Range<usize>>, FasmSectionError> {
    let Some(file) = file.strip_suffix(TRAILER_MAGIC) else {
        return Ok(None);
    };
    file.split_last_chunk()
        .and_then(|(body, length)| {
            let length = usize::try_from(u64::from_le_bytes(*length)).ok()?;
            let start = body.len().checked_sub(length)?;
            start
                .is_multiple_of(SECTION_ALIGN)
                .then_some(Some(start..body.len()))
        })
        .ok_or(FasmSectionError::Trailer)
}
