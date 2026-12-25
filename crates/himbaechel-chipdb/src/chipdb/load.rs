use super::chip::{Backing, KnownIds};
use super::{ChipDb, ChipDbError};
use memmap2::Mmap;
use std::path::Path;

impl ChipDb {
    /// Load a database that embeds every constid string, or whose FASM section has the known ones.
    pub fn load(path: &Path) -> Result<Self, ChipDbError> {
        Self::open(map(path)?, KnownIds::Embedded)
    }

    /// Load a database generated for a uarch whose `constids.inc` is compiled
    /// in, which is how every stock himbaechel chipdb is built.
    ///
    /// `known` must be the uarch's `constids.inc` in file order -- see
    /// [`parse_constids_inc`](super::parse_constids_inc). A FASM section must have the same list.
    pub fn load_with_known_constids(path: &Path, known: &[String]) -> Result<Self, ChipDbError> {
        Self::open(map(path)?, KnownIds::Exactly(known))
    }

    /// Load a database with the `constids.inc` that `constids_of` gives for its uarch.
    /// The known IDs of a FASM section come first, so `constids_of` is then not asked.
    pub fn load_with_uarch_constids(
        path: &Path,
        constids_of: impl Fn(&str) -> Vec<String>,
    ) -> Result<Self, ChipDbError> {
        Self::open(map(path)?, KnownIds::OfUarch(&constids_of))
    }
}

fn map(path: &Path) -> Result<Backing, ChipDbError> {
    let file = std::fs::File::open(path)?;
    Ok(Backing::Mapped(unsafe { Mmap::map(&file)? }))
}
