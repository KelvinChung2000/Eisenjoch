//! The sections that stand behind the chip data of a file.
//!
//! A section is a body, the length of the body and the magic of its kind. It starts at a multiple
//! of [`SECTION_ALIGN`]. The next one starts directly behind it, so the padding is in the body.

mod error;
mod read;
mod write;

use std::ops::Range;

pub use error::SectionError;
pub(crate) use read::{decode, item, optional, SectionBody};
pub(crate) use write::{code, optional_index, Prologue, Written};

/// The records of a section, with fields that the module above can read.
macro_rules! records {
    ($($name:ident { $($field:ident: $type:ty),* $(,)? })*) => {$(
        #[derive(
            Clone,
            Copy,
            zerocopy::FromBytes,
            zerocopy::IntoBytes,
            zerocopy::KnownLayout,
            zerocopy::Immutable,
            zerocopy::Unaligned,
        )]
        #[repr(C, packed)]
        pub(super) struct $name {
            $(pub(super) $field: $type,)*
        }
    )*};
}
pub(crate) use records;

const SECTION_ALIGN: usize = 8;

/// `None` as an index of a record.
pub(crate) const ABSENT: u32 = u32::MAX;

/// The kinds in the order in which a file holds them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
pub enum SectionKind {
    #[display("FASM")]
    Fasm,
    #[display("device")]
    Device,
}

impl SectionKind {
    const ALL: [Self; 2] = [Self::Fasm, Self::Device];

    fn magic(self) -> &'static [u8; 8] {
        match self {
            Self::Fasm => b"FASMSECT",
            Self::Device => b"DEVICSEC",
        }
    }
}

/// Where the chip data of a file ends and where its sections are.
pub(crate) struct Sections {
    pub(crate) chip_data: usize,
    found: Vec<(SectionKind, Range<usize>)>,
}

impl Sections {
    pub(crate) fn locate(file: &[u8]) -> Result<Self, SectionError> {
        let mut sections = Self {
            chip_data: file.len(),
            found: Vec::new(),
        };
        while let Some((kind, body)) = last_section(&file[..sections.chip_data])? {
            if sections.get(kind).is_some() {
                return Err(SectionError::Repeated { section: kind });
            }
            sections.chip_data = body.start;
            sections.found.push((kind, body));
        }
        Ok(sections)
    }

    pub(crate) fn get(&self, kind: SectionKind) -> Option<&Range<usize>> {
        let mut found = self.found.iter();
        found.find(|(other, _)| *other == kind).map(|(_, at)| at)
    }
}

fn last_section(file: &[u8]) -> Result<Option<(SectionKind, Range<usize>)>, SectionError> {
    let mut kinds = SectionKind::ALL.into_iter();
    let ending = kinds.find_map(|kind| Some((kind, file.strip_suffix(kind.magic())?)));
    let Some((section, file)) = ending else {
        return Ok(None);
    };
    file.split_last_chunk()
        .and_then(|(body, length)| {
            let length = usize::try_from(u64::from_le_bytes(*length)).ok()?;
            let start = body.len().checked_sub(length)?;
            let aligned = start.is_multiple_of(SECTION_ALIGN);
            aligned.then_some(Some((section, start..body.len())))
        })
        .ok_or(SectionError::Trailer { section })
}

/// `file` with `body` as its section `kind`. The other sections stay.
pub(crate) fn with_section(
    file: &[u8],
    kind: SectionKind,
    body: &[u8],
) -> Result<Vec<u8>, SectionError> {
    let present = Sections::locate(file)?;
    let others = present.found.iter().filter(|(other, _)| *other != kind);
    let mut bodies: Vec<(SectionKind, &[u8])> = others
        .map(|(other, at)| (*other, &file[at.clone()]))
        .collect();
    bodies.push((kind, body));
    bodies.sort_unstable_by_key(|&(kind, _)| kind);

    let mut out = file[..present.chip_data].to_vec();
    pad(&mut out);
    let last = bodies.len() - 1;
    for (index, (kind, body)) in bodies.into_iter().enumerate() {
        let start = out.len();
        out.extend_from_slice(body);
        if index < last {
            pad(&mut out);
        }
        let length = (out.len() - start) as u64;
        out.extend_from_slice(&length.to_le_bytes());
        out.extend_from_slice(kind.magic());
    }
    Ok(out)
}

fn pad(out: &mut Vec<u8>) {
    out.resize(out.len().next_multiple_of(SECTION_ALIGN), 0);
}
