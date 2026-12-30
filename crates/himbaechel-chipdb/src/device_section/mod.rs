//! The facts of a device that its chip data does not show, appended to its chip database.
//!
//! The section is an owned model, the same one for reading and writing. An index refers to a
//! list of the same tile type of the chip data.

mod check;
mod error;
mod model;
mod read;
mod records;
mod write;

pub use error::DeviceSectionError;
pub use model::{
    ConfiguredCell, Contexts, DeviceSection, LogicCell, LutType, OptionalPin, PipChains,
    RegisterCell, Site, TableCell, TileType, Variant,
};
pub(crate) use read::read;

use crate::chipdb::{ChipDb, ChipDbError};
use crate::sections::{with_section, SectionKind, Sections};

const SECTION_VERSION: u32 = 2;

/// The bytes of `chipdb` with `section`, which replaces a device section that is already there.
/// The result passed every check of the reader, so it loads.
pub fn with_device_section(
    chipdb: &ChipDb,
    section: &DeviceSection,
) -> Result<Vec<u8>, ChipDbError> {
    let bytes = with_section(
        chipdb.bytes(),
        SectionKind::Device,
        &write::encode(section)?,
    )?;
    let sections = Sections::locate(&bytes)?;
    let written = sections.get(SectionKind::Device);
    read(&bytes, written.expect("the section was written"), chipdb)?;
    Ok(bytes)
}
