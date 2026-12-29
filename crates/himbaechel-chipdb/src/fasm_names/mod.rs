//! FASM names that refer to wires, PIPs, features and tiles by name.
//!
//! A chip database generator knows the names of all that it creates. It lists them in
//! [`FasmNames`], and [`with_fasm_names`] finds the indices that the FASM section holds.

mod error;
mod file;
mod model;
mod resolve;
mod settings;

pub use error::{FasmNamesError, FasmNamesFileError};
pub use file::with_fasm_names_file;
pub use model::{FasmNames, Lut, Pin, Pip, Setting, SettingKind, Site, Tile, TileType};
pub use settings::site_settings;

pub use crate::fasm_section::{Bit, Constant, Feature, LutOutput, PinDirection, PipKind};

use crate::chipdb::{ChipDb, ChipDbError};
use crate::fasm_section::{self, with_fasm_section};

/// The bytes of `chipdb` with `names`, which replace FASM names that are already there.
/// Every wire, PIP and tile must be in the chip data, and every PIP and tile must have an entry.
pub fn with_fasm_names(chipdb: &[u8], names: &FasmNames) -> Result<Vec<u8>, FasmNamesError> {
    let chip_data = fasm_section::chip_data(chipdb).map_err(ChipDbError::from)?;
    let chipdb = ChipDb::from_bytes_with_known_constids(chip_data, &names.known_ids)?;
    let section = resolve::resolve(names, &chipdb)?;
    Ok(with_fasm_section(chip_data, &section)?)
}
