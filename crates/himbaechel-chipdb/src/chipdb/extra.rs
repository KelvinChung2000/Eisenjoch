use std::ptr::from_ref;

use zerocopy::{FromBytes, Immutable, KnownLayout, Unaligned};

use super::validate::{Site, Validator};
use super::{ChipDb, ChipDbError, RelPtr, RelSlice};

/// The records behind an `extra_data` pointer have a layout of their uarch, so loading cannot check
/// them. These functions check the bounds, and `name` stands for the record in an error.
impl ChipDb {
    /// `None` when the record of this database that holds `extra_data` has none.
    pub fn extra_data<T: FromBytes + KnownLayout + Immutable + Unaligned>(
        &self,
        name: &'static str,
        extra_data: &RelPtr<u8>,
    ) -> Result<Option<&T>, ChipDbError> {
        if extra_data.is_null() {
            return Ok(None);
        }
        let (_, record) = Validator::new(self.bytes())
            .pointee(&self.site(name, extra_data), extra_data.offset)?;
        Ok(Some(record))
    }

    /// The first `count` words of the record behind `extra_data`, or none without a record.
    pub fn extra_words(
        &self,
        name: &'static str,
        extra_data: &RelPtr<u8>,
        count: u16,
    ) -> Result<Vec<i32>, ChipDbError> {
        if extra_data.is_null() {
            return Ok(Vec::new());
        }
        let file = Validator::new(self.bytes());
        let at = self.site(name, extra_data);
        (0..i32::from(count))
            .map(|word| {
                let offset = extra_data
                    .offset
                    .saturating_add(word * size_of::<i32>() as i32);
                let (_, word) = file.pointee::<[u8; 4]>(&at, offset)?;
                Ok(i32::from_ne_bytes(*word))
            })
            .collect()
    }

    /// The items of `list`, a field of a record that [`extra_data`](Self::extra_data) returned.
    pub fn extra_list<T: FromBytes + KnownLayout + Immutable>(
        &self,
        name: &'static str,
        list: &RelSlice<T>,
    ) -> Result<&[T], ChipDbError> {
        Ok(Validator::new(self.bytes())
            .slice(&self.site(name, list), list)?
            .items)
    }

    pub(super) fn site<T>(&self, name: &'static str, field: &T) -> Site<'static> {
        let file = self.bytes().as_ptr().addr();
        Site::root(name, from_ref(field).addr().wrapping_sub(file))
    }
}
