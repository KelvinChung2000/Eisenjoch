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
