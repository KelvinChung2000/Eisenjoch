use indexmap::IndexSet;
use zerocopy::{Immutable, IntoBytes};

const LIST_ALIGN: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a list lies more than 2 GiB from the field that refers to it. Split the chip database.")]
pub struct RelRangeError;

/// Appends lists to a file. A record refers to a string by its number in `strings`.
pub(crate) struct RelWriter<'a> {
    bytes: Vec<u8>,
    pub(crate) strings: IndexSet<&'a str>,
}

impl RelWriter<'_> {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            strings: IndexSet::new(),
        }
    }

    pub(crate) fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    pub(crate) fn align(&mut self, align: usize) {
        self.bytes
            .resize(self.bytes.len().next_multiple_of(align), 0);
    }

    pub(crate) fn push<T: IntoBytes + Immutable>(&mut self, items: &[T]) -> usize {
        self.align(LIST_ALIGN);
        let start = self.bytes.len();
        self.bytes.extend_from_slice(items.as_bytes());
        start
    }

    pub(crate) fn point(&mut self, field: usize, target: usize) -> Result<(), RelRangeError> {
        let offset = i32::try_from(target as i64 - field as i64).ok();
        self.overwrite(field, &offset.ok_or(RelRangeError)?.to_ne_bytes());
        Ok(())
    }

    /// Append `items`, make the relative slice at `field` refer to them and return their position.
    pub(crate) fn link<T: IntoBytes + Immutable>(
        &mut self,
        field: usize,
        items: &[T],
    ) -> Result<usize, RelRangeError> {
        let start = self.push(items);
        if !items.is_empty() {
            let length = u32::try_from(items.len()).ok().ok_or(RelRangeError)?;
            self.point(field, start)?;
            self.overwrite(field + size_of::<i32>(), &length.to_ne_bytes());
        }
        Ok(start)
    }

    /// Link a list with the `record` of each item to `field`. Then `fill` links the lists of the
    /// item to the fields of its record, which starts at the given position.
    pub(crate) fn link_records<I: Iterator + Clone, R, E>(
        &mut self,
        field: usize,
        items: I,
        mut record: impl FnMut(&mut Self, I::Item) -> Result<R, E>,
        mut fill: impl FnMut(&mut Self, usize, I::Item) -> Result<(), E>,
    ) -> Result<(), E>
    where
        R: IntoBytes + Immutable,
        E: From<RelRangeError>,
    {
        let records = items.clone().map(|item| record(self, item));
        let records = records.collect::<Result<Vec<_>, E>>()?;
        let start = self.link(field, &records)?;
        positions::<R>(start)
            .zip(items)
            .try_for_each(|(at, item)| fill(self, at, item))
    }

    fn overwrite(&mut self, at: usize, bytes: &[u8]) {
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }
}

pub(crate) fn positions<T>(start: usize) -> impl Iterator<Item = usize> {
    (start..).step_by(size_of::<T>())
}
