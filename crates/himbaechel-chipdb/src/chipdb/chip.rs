//! The `ChipDb` handle and its loading.

use std::borrow::Cow;
use std::ffi::CStr;
use std::ops::Range;
use std::sync::OnceLock;

use memmap2::Mmap;
use zerocopy::IntoBytes;

use super::pod::{ChipInfoPod, ChipInfoTailPod};
use super::validate::validate;
use super::ChipDbError;
use super::FormatVersion;
use super::WireId;
use crate::device_section::{self, DeviceSection};
use crate::fasm_section::{FasmSection, SectionReader};
use crate::sections::{SectionKind, Sections};

/// One constid table entry. The file stores only ids past `known_id_count`; the generator's
/// `constids.inc` supplies the rest, so entries are borrowed or owned.
pub(super) enum ConstIdStr {
    /// Points into the backing bytes; valid for as long as the `ChipDb` lives.
    Embedded(*const u8),
    /// Supplied by the caller from the generator's `constids.inc`.
    Known(String),
    /// A null entry in the file's id table.
    Missing,
}

/// Where the constids that a file only counts come from, unless its FASM section has them.
pub(super) enum KnownIds<'a> {
    Embedded,
    Exactly(&'a [String]),
    OfUarch(&'a dyn Fn(&str) -> Vec<String>),
}

/// The bytes a `ChipDb` points into, 8-byte aligned so `RelSlice<i32>` can be.
pub(super) enum Backing {
    Owned { words: Vec<u64>, len: usize },
    Mapped(Mmap),
}

impl Backing {
    fn copy_of(bytes: &[u8]) -> Self {
        let mut words = vec![0u64; bytes.len().div_ceil(size_of::<u64>())];
        words.as_mut_bytes()[..bytes.len()].copy_from_slice(bytes);
        Self::Owned {
            words,
            len: bytes.len(),
        }
    }

    fn bytes(&self) -> &[u8] {
        match self {
            Self::Owned { words, len } => &words.as_bytes()[..*len],
            Self::Mapped(mmap) => mmap,
        }
    }
}

struct LazyFasm {
    section: Range<usize>,
    loaded: OnceLock<FasmSection>,
}

pub struct ChipDb {
    pub(super) backing: Backing,
    pub(super) chip_info: *const ChipInfoPod,
    pub(super) version: FormatVersion,
    pub(super) constid_strs: Vec<ConstIdStr>,
    /// Built on first use. See [`ChipDb::constid_canon`].
    pub(super) constid_canon: OnceLock<ConstIdCanon>,
    /// Built on first use. See [`ChipDb::global_network`].
    pub(super) global_network: OnceLock<rustc_hash::FxHashSet<WireId>>,
    pub(super) names: OnceLock<super::names::NameIndex>,
    fasm: Option<LazyFasm>,
    device: Option<DeviceSection>,
}

/// Constids that spell the same string collapsed to one representative, so a name comparison
/// becomes an integer comparison.
pub(super) struct ConstIdCanon {
    /// `canon[i]` is the lowest constid spelling the same string as `i`.
    pub(super) canon: Vec<i32>,
    pub(super) by_name: rustc_hash::FxHashMap<String, i32>,
}

impl std::fmt::Debug for ChipDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChipDb")
            .field("name", &self.name())
            .field("width", &self.width())
            .field("height", &self.height())
            .field("num_tiles", &self.num_tiles())
            .finish()
    }
}

unsafe impl Send for ChipDb {}
unsafe impl Sync for ChipDb {}

impl ChipDb {
    /// Load a database that embeds every constid string, or whose FASM section has the known ones.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ChipDbError> {
        Self::open(Backing::copy_of(bytes), KnownIds::Embedded)
    }

    /// Load a database from bytes with the generator's `constids.inc` in file order.
    /// A FASM section must have the same list.
    pub fn from_bytes_with_known_constids(
        bytes: &[u8],
        known: &[String],
    ) -> Result<Self, ChipDbError> {
        Self::open(Backing::copy_of(bytes), KnownIds::Exactly(known))
    }

    /// Load a database from bytes with the `constids.inc` that `constids_of` gives for its uarch.
    /// The known IDs of a FASM section come first, so `constids_of` is then not asked.
    pub fn from_bytes_with_uarch_constids(
        bytes: &[u8],
        constids_of: impl Fn(&str) -> Vec<String>,
    ) -> Result<Self, ChipDbError> {
        Self::open(Backing::copy_of(bytes), KnownIds::OfUarch(&constids_of))
    }

    /// The bytes of the file, its sections included.
    pub fn bytes(&self) -> &[u8] {
        self.backing.bytes()
    }

    /// The FASM names, for a database whose file has a FASM section.
    pub fn fasm(&self) -> Option<&FasmSection> {
        self.fasm.as_ref().map(|fasm| {
            fasm.loaded.get_or_init(|| {
                let bytes = self.backing.bytes();
                let known_ids = SectionReader::open(bytes, &fasm.section)
                    .expect("FASM section was validated on open")
                    .known_ids()
                    .expect("FASM section known_ids were validated on open");
                SectionReader::open(bytes, &fasm.section)
                    .expect("FASM section was validated on open")
                    .read(known_ids, self)
                    .expect("FASM section was validated on open")
            })
        })
    }

    /// The facts of the device, for a database whose file has a device section.
    pub fn device(&self) -> Option<&DeviceSection> {
        self.device.as_ref()
    }

    pub(super) fn open(backing: Backing, known: KnownIds<'_>) -> Result<Self, ChipDbError> {
        let bytes = backing.bytes();
        let sections = Sections::locate(bytes)?;
        let chip_data = &bytes[..sections.chip_data];
        let (chip_info, version) = validate(chip_data)?;
        let chip_info = chip_data
            .as_ptr()
            .wrapping_add(chip_info)
            .cast::<ChipInfoPod>();
        let named = match sections.get(SectionKind::Fasm) {
            Some(section) => {
                let known_ids = SectionReader::open(bytes, section)?.known_ids()?;
                Some((section.clone(), known_ids))
            }
            None => None,
        };
        let section_ids = named.as_ref().map(|(_, known_ids)| known_ids.as_slice());
        let uarch = unsafe { CStr::from_ptr((*chip_info).uarch.get().cast()) };
        let known_ids = agreed_known_ids(section_ids, known, &uarch.to_string_lossy())?;
        let tail = unsafe { &*tail(chip_info, version) };
        let constid_strs = constid_strs(tail, &known_ids, named.is_some())?;
        let mut chipdb = Self {
            backing,
            chip_info,
            version,
            constid_strs,
            constid_canon: OnceLock::new(),
            global_network: OnceLock::new(),
            names: OnceLock::new(),
            fasm: None,
            device: None,
        };
        if let Some((section, _)) = named {
            let reader = SectionReader::open(chipdb.backing.bytes(), &section)?;
            reader.validate(&chipdb)?;
            chipdb.fasm = Some(LazyFasm {
                section,
                loaded: OnceLock::new(),
            });
        }
        if let Some(section) = sections.get(SectionKind::Device) {
            let device = device_section::read(chipdb.backing.bytes(), section, &chipdb)?;
            chipdb.device = Some(device);
        }
        Ok(chipdb)
    }
}

pub(super) fn tail(
    chip_info: *const ChipInfoPod,
    version: FormatVersion,
) -> *const ChipInfoTailPod {
    chip_info.wrapping_byte_add(version.tail_offset()).cast()
}

fn agreed_known_ids<'a>(
    section: Option<&'a [String]>,
    known: KnownIds<'a>,
    uarch: &str,
) -> Result<Cow<'a, [String]>, ChipDbError> {
    match (section, known) {
        (Some(section), KnownIds::Exactly(supplied)) if section != supplied => {
            let same = section
                .iter()
                .zip(supplied)
                .take_while(|(section, supplied)| section == supplied)
                .count();
            Err(ChipDbError::KnownConstidConflict { id: same + 1 })
        }
        (Some(ids), _) | (None, KnownIds::Exactly(ids)) => Ok(Cow::Borrowed(ids)),
        (None, KnownIds::OfUarch(constids_of)) => Ok(Cow::Owned(constids_of(uarch))),
        (None, KnownIds::Embedded) => Ok(Cow::Borrowed(&[])),
    }
}

/// `known` holds the generator's `constids.inc` entries, ids `1..=known.len()`; id 0 is the empty
/// string, which `known_id_count` counts too. A `known_id_count` of 0 or 1 needs `known` empty.
/// Any other mismatch is rejected, since an off-by-one would shift every name by a constant.
fn constid_strs(
    tail: &ChipInfoTailPod,
    known: &[String],
    has_fasm_section: bool,
) -> Result<Vec<ConstIdStr>, ChipDbError> {
    let Some(ids) = tail.constids() else {
        return Ok(Vec::new());
    };
    let empty_string = (ids.known_id_count > 0).then(String::new);
    let db_count = ids.known_id_count - i32::from(empty_string.is_some());
    let supplied = known.len() as i32;
    if db_count != supplied {
        return Err(ChipDbError::KnownConstidMismatch {
            db_count,
            supplied,
            has_fasm_section,
        });
    }
    let known = empty_string.into_iter().chain(known.iter().cloned());
    let embedded = ids.bba_ids.get().iter().map(|text| {
        if text.is_null() {
            ConstIdStr::Missing
        } else {
            ConstIdStr::Embedded(text.get())
        }
    });
    Ok(known.map(ConstIdStr::Known).chain(embedded).collect())
}

/// Parse a himbaechel `constids.inc`: one `X(NAME)` per line, blanks and
/// anything else ignored, in file order. The order *is* the id numbering, which
/// is why this mirrors the C++ macro expansion rather than sorting.
pub fn parse_constids_inc(src: &str) -> Vec<String> {
    src.lines()
        .filter_map(|line| {
            let l = line.trim();
            let rest = l.strip_prefix("X(")?;
            rest.strip_suffix(')').map(|name| name.trim().to_owned())
        })
        .collect()
}
