use std::cell::Cell;
use std::mem::offset_of;
use std::ops::Range;

use zerocopy::{FromBytes, Immutable, KnownLayout, Unaligned};

use super::write::Prologue;
use super::{SectionError, SectionKind, ABSENT};
use crate::chipdb::validate::{field, index, Items, Site as Place, Validator};
use crate::chipdb::{ChipDbError, Fault, RelSlice};

/// The body of a section, whose header starts with a [`Prologue`].
pub(crate) struct SectionBody<'a> {
    file: Validator<'a>,
    root: Place<'static>,
    strings: Items<'a, RelSlice<u8>>,
    cached_strings: Vec<Cell<Option<&'a str>>>,
    /// The bytes that lists can still take. No two lists of a section share bytes.
    unread: Cell<usize>,
}

impl<'a> SectionBody<'a> {
    /// `name` is the first part of the path that a fault names.
    pub(crate) fn open(
        file: &'a [u8],
        at: &Range<usize>,
        name: &'static str,
        (section, supported): (SectionKind, u32),
    ) -> Result<Self, ChipDbError> {
        let file = Validator::new(&file[..at.end]);
        let root = Place::root(name, at.start);
        let (_, version) = file.pointee::<[u8; 4]>(&field!(root, Prologue, version), 0)?;
        let found = u32::from_ne_bytes(*version);
        if found != supported {
            return Err(ChipDbError::Section(SectionError::Version {
                section,
                found,
                supported,
            }));
        }
        let (_, prologue) = file.pointee::<Prologue>(&root, 0)?;
        let strings = file.slice(&field!(root, Prologue, strings), &prologue.strings)?;
        let cached_strings = vec![Cell::new(None); strings.len()];
        Ok(Self {
            file,
            root,
            strings,
            cached_strings,
            unread: Cell::new(at.len()),
        })
    }

    pub(crate) fn root(&self) -> &Place<'static> {
        &self.root
    }

    pub(crate) fn header<T: FromBytes + KnownLayout + Immutable + Unaligned>(
        &self,
    ) -> Result<&'a T, ChipDbError> {
        self.file
            .pointee::<T>(&self.root, 0)
            .map(|(_, header)| header)
    }

    pub(crate) fn slice<T: FromBytes + KnownLayout + Immutable>(
        &self,
        at: &Place<'_>,
        records: &RelSlice<T>,
    ) -> Result<Items<'a, T>, ChipDbError> {
        let records = self.file.slice(at, records)?;
        let unread = self.unread.get().checked_sub(size_of_val(records.items));
        self.unread
            .set(unread.ok_or_else(|| at.fault(Fault::SharedList))?);
        Ok(records)
    }

    pub(crate) fn list<T: FromBytes + KnownLayout + Immutable + 'a, U>(
        &self,
        at: &Place<'_>,
        records: &RelSlice<T>,
        read: impl Fn(&Place<'_>, &T) -> Result<U, ChipDbError>,
    ) -> Result<Vec<U>, ChipDbError> {
        let records = self.slice(at, records)?;
        records
            .sites(at)
            .map(|(at, record)| read(&at, record))
            .collect()
    }

    pub(crate) fn texts(
        &self,
        at: &Place<'_>,
        ids: &RelSlice<u32>,
    ) -> Result<Vec<String>, ChipDbError> {
        self.list(at, ids, |at, &id| self.text(at, id))
    }

    pub(crate) fn text_str(&self, at: &Place<'_>, id: u32) -> Result<&'a str, ChipDbError> {
        let position = index(at, id.into(), self.strings.len())?;
        if let Some(cached) = self.cached_strings[position].get() {
            return Ok(cached);
        }
        let strings_at = field!(self.root, Prologue, strings);
        let at = self.strings.site(&strings_at, position);
        let bytes = self.file.slice(&at, &self.strings.items[position])?.items;
        let Ok(text) = std::str::from_utf8(bytes) else {
            return Err(at.fault(Fault::NotUtf8));
        };
        self.cached_strings[position].set(Some(text));
        Ok(text)
    }

    pub(crate) fn text(&self, at: &Place<'_>, id: u32) -> Result<String, ChipDbError> {
        self.text_str(at, id).map(str::to_owned)
    }

    /// Borrow a string already validated by [`Self::text_str`].
    pub(crate) fn validated_str(&self, id: u32) -> &'a str {
        self.cached_strings[id as usize]
            .get()
            .expect("string was validated during structural check")
    }

    /// Indices into a table of `len` entries.
    pub(crate) fn items(
        &self,
        at: &Place<'_>,
        indices: &RelSlice<u32>,
        len: usize,
    ) -> Result<Vec<u32>, ChipDbError> {
        self.list(at, indices, |at, &index| item(at, index, len))
    }
}

pub(crate) fn item(at: &Place<'_>, value: u32, len: usize) -> Result<u32, ChipDbError> {
    index(at, value.into(), len).map(|_| value)
}

pub(crate) fn optional(at: &Place<'_>, value: u32, len: usize) -> Result<Option<u32>, ChipDbError> {
    match value {
        ABSENT => Ok(None),
        value => item(at, value, len).map(Some),
    }
}

pub(crate) fn decode<T: Copy>(at: &Place<'_>, values: &[T], code: u32) -> Result<T, ChipDbError> {
    index(at, code.into(), values.len()).map(|position| values[position])
}
