use super::{SectionKind, ABSENT};
use crate::chipdb::RelRangeError;

/// Why a section cannot be found, read or written, whatever its kind is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SectionError {
    #[error(
        "the length of the {section} section does not fit the file. Regenerate the chip database."
    )]
    Trailer { section: SectionKind },
    #[error("the file has two {section} sections. Regenerate the chip database.")]
    Repeated { section: SectionKind },
    #[error(
        "the {section} section has version {found}, and this release reads version {supported}. \
         Regenerate the chip database with a matching writer."
    )]
    Version {
        section: SectionKind,
        found: u32,
        supported: u32,
    },
    #[error("index {ABSENT} marks an absent index in the file. Use a lower index.")]
    ReservedIndex,
    #[error(transparent)]
    TooLarge(#[from] RelRangeError),
}
