//! The `ChipDb` handle and its loading.

use std::borrow::Cow;
use std::ffi::CStr;

use memmap2::Mmap;
use zerocopy::IntoBytes;

use super::pod::{ChipInfoPod, ChipInfoTailPod};
use super::validate::validate;
use super::ChipDbError;
use super::FormatVersion;
use super::WireId;
use crate::fasm_section::{self, FasmSection, SectionReader};
use crate::read_packed;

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

pub struct ChipDb {
    pub(super) _backing: Backing,
    pub(super) chip_info: *const ChipInfoPod,
    pub(super) version: FormatVersion,
    pub(super) constid_strs: Vec<ConstIdStr>,
    /// Built on first use. See [`ChipDb::constid_canon`].
    pub(super) constid_canon: std::sync::OnceLock<ConstIdCanon>,
    /// Built on first use. See [`ChipDb::global_network`].
    pub(super) global_network: std::sync::OnceLock<rustc_hash::FxHashSet<WireId>>,
    pub(super) names: std::sync::OnceLock<super::names::NameIndex>,
    /// Built on first use. See [`ChipDb::dense_wires`].
    pub(super) dense_wires: std::sync::OnceLock<super::DenseWires>,
    pub(super) flat_wires: std::sync::OnceLock<super::FlatWires>,
    pub(super) flat_pips: std::sync::OnceLock<super::FlatPips>,
    fasm: Option<FasmSection>,
}

/// Constids that spell the same string collapsed to one representative, so a name comparison
/// becomes an integer comparison.
pub struct ConstIdCanon {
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

    /// The bytes of the file, FASM section included.
    pub fn bytes(&self) -> &[u8] {
        self._backing.bytes()
    }

    /// The FASM names, for a database whose file has a FASM section.
    pub fn fasm(&self) -> Option<&FasmSection> {
        self.fasm.as_ref()
    }

    pub(super) fn open(backing: Backing, known: KnownIds<'_>) -> Result<Self, ChipDbError> {
        let bytes = backing.bytes();
        let section = fasm_section::locate(bytes)?;
        let chip_data = match &section {
            Some(section) => &bytes[..section.start],
            None => bytes,
        };
        let (chip_info, version) = validate(chip_data)?;
        let chip_info = chip_data.as_ptr().wrapping_add(chip_info) as *const ChipInfoPod;
        let named = match section {
            Some(section) => {
                let known_ids = SectionReader::open(bytes, &section)?.known_ids()?;
                Some((section, known_ids))
            }
            None => None,
        };
        let section_ids = named.as_ref().map(|(_, known_ids)| known_ids.as_slice());
        let uarch = unsafe { CStr::from_ptr((*chip_info).uarch.get().cast()) };
        let known_ids = agreed_known_ids(section_ids, known, &uarch.to_string_lossy())?;
        let constid_strs =
            unsafe { build_constid_table(tail(chip_info, version), &known_ids, named.is_some())? };
        let mut chipdb = Self {
            _backing: backing,
            chip_info,
            version,
            constid_strs,
            constid_canon: std::sync::OnceLock::new(),
            global_network: std::sync::OnceLock::new(),
            names: std::sync::OnceLock::new(),
            dense_wires: std::sync::OnceLock::new(),
            flat_wires: std::sync::OnceLock::new(),
            flat_pips: std::sync::OnceLock::new(),
            fasm: None,
        };
        if let Some((section, known_ids)) = named {
            let reader = SectionReader::open(chipdb._backing.bytes(), &section)?;
            chipdb.fasm = Some(reader.read(known_ids, &chipdb)?);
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
pub(crate) unsafe fn build_constid_table(
    chip_info_tail: *const ChipInfoTailPod,
    known: &[String],
    has_fasm_section: bool,
) -> Result<Vec<ConstIdStr>, ChipDbError> {
    let extra_constids_ptr = (*chip_info_tail).extra_constids.get();
    if extra_constids_ptr.is_null() || (*chip_info_tail).extra_constids.is_null() {
        return Ok(Vec::new());
    }

    let known_id_count: i32 = read_packed!(*extra_constids_ptr, known_id_count);

    let empty_string = i32::from(known_id_count > 0);
    let (db_count, supplied) = (known_id_count - empty_string, known.len() as i32);
    if db_count != supplied {
        return Err(ChipDbError::KnownConstidMismatch {
            db_count,
            supplied,
            has_fasm_section,
        });
    }

    let bba_ids = (*extra_constids_ptr).bba_ids.get();
    let mut table = Vec::with_capacity(known_id_count.max(0) as usize + bba_ids.len());

    if known_id_count > 0 {
        table.push(ConstIdStr::Known(String::new()));
        for name in known {
            table.push(ConstIdStr::Known(name.clone()));
        }
    }

    for relptr in bba_ids {
        if relptr.is_null() {
            table.push(ConstIdStr::Missing);
        } else {
            table.push(ConstIdStr::Embedded(relptr.get()));
        }
    }

    Ok(table)
}

/// Parse a himbaechel `constids.inc`: one `X(NAME)` per line, blanks and
/// anything else ignored, in file order. The order *is* the id numbering, which
/// is why this mirrors the C++ macro expansion rather than sorting.
pub fn parse_constids_inc(src: &str) -> Vec<String> {
    src.lines()
        .filter_map(|line| {
            let l = line.trim();
            let rest = l.strip_prefix("X(")?;
            rest.strip_suffix(')').map(|name| name.trim().to_string())
        })
        .collect()
}
