use super::chip::Backing;
use super::*;
use memmap2::Mmap;
use std::path::Path;

impl ChipDb {
    /// Load a database that embeds every constid string, or whose FASM section has the known ones.
    pub fn load(path: &Path) -> Result<Self, ChipDbError> {
        Self::open(map(path)?, None)
    }

    /// Load a database generated for a uarch whose `constids.inc` is compiled
    /// in, which is how every stock himbaechel chipdb is built.
    ///
    /// `known` must be the uarch's `constids.inc` in file order -- see
    /// [`parse_constids_inc`]. A FASM section must have the same list.
    pub fn load_with_known_constids(path: &Path, known: &[String]) -> Result<Self, ChipDbError> {
        Self::open(map(path)?, Some(known))
    }
}

fn map(path: &Path) -> Result<Backing, ChipDbError> {
    let file = std::fs::File::open(path)?;
    Ok(Backing::Mapped(unsafe { Mmap::map(&file)? }))
}
