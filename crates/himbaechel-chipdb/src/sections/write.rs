use std::mem::{offset_of, take};

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

use super::{SectionError, ABSENT};
use crate::chipdb::relwriter::RelWriter;
use crate::chipdb::RelSlice;

pub(crate) type Written = Result<(), SectionError>;

/// The fields that the header of each section starts with.
#[derive(Clone, Copy, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub(crate) struct Prologue {
    pub(super) version: u32,
    pub(super) strings: RelSlice<RelSlice<u8>>,
}

impl Prologue {
    pub(crate) fn new(version: u32) -> Self {
        Self {
            version,
            strings: RelSlice::EMPTY,
        }
    }
}

impl<'a> RelWriter<'a> {
    pub(crate) fn text(&mut self, text: &'a str) -> u32 {
        self.strings.insert_full(text).0 as u32
    }

    pub(crate) fn texts(&mut self, field: usize, texts: &'a [String]) -> Written {
        let ids: Vec<u32> = texts.iter().map(|text| self.text(text)).collect();
        self.link(field, &ids)?;
        Ok(())
    }

    /// Write the strings behind the lists that refer to them, for the prologue at `header`.
    pub(crate) fn finish(mut self, header: usize) -> Result<Vec<u8>, SectionError> {
        let strings = take(&mut self.strings);
        self.link_records(
            header + offset_of!(Prologue, strings),
            strings.iter(),
            |_, _| Ok(RelSlice::<u8>::EMPTY),
            |out, at, text| -> Written {
                out.link(at, text.as_bytes())?;
                Ok(())
            },
        )?;
        Ok(self.into_bytes())
    }
}

pub(crate) fn optional_index(index: Option<u32>) -> Result<u32, SectionError> {
    match index {
        Some(ABSENT) => Err(SectionError::ReservedIndex),
        Some(index) => Ok(index),
        None => Ok(ABSENT),
    }
}

pub(crate) fn code<T: PartialEq + Copy>(values: &[T], value: T) -> u16 {
    values
        .iter()
        .position(|candidate| *candidate == value)
        .expect("the code table holds every value") as u16
}
