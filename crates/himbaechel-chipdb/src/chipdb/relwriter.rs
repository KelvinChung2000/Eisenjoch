use zerocopy::{Immutable, IntoBytes};

const LIST_ALIGN: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a list lies more than 2 GiB from the field that refers to it. Split the chip database.")]
pub struct RelRangeError;

pub(crate) struct RelWriter {
    bytes: Vec<u8>,
}

impl RelWriter {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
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
        let offset = i32::try_from(target as i64 - field as i64).map_err(|_| RelRangeError)?;
        self.overwrite(field, &offset.to_ne_bytes());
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
            let length = u32::try_from(items.len()).map_err(|_| RelRangeError)?;
            self.point(field, start)?;
            self.overwrite(field + size_of::<i32>(), &length.to_ne_bytes());
        }
        Ok(start)
    }

    fn overwrite(&mut self, at: usize, bytes: &[u8]) {
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }
}

pub(crate) fn positions<T>(start: usize) -> impl Iterator<Item = usize> {
    (start..).step_by(size_of::<T>())
}
