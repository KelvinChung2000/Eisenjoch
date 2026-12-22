//! Self-relative pointers into the chipdb blob: each offset counts from the offset field itself.

use std::fmt;
use std::marker::PhantomData;

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout, Unaligned};

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct RelPtr<T> {
    pub offset: i32,
    pub _phantom: PhantomData<T>,
}

impl<T> RelPtr<T> {
    pub const NULL: Self = Self {
        offset: 0,
        _phantom: PhantomData,
    };

    #[inline]
    pub fn get(&self) -> *const T {
        let self_addr = std::ptr::addr_of!(self.offset) as usize;
        let offset = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(self.offset)) };
        self_addr.wrapping_add(offset as isize as usize) as *const T
    }

    #[inline]
    pub fn is_null(&self) -> bool {
        let offset = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(self.offset)) };
        offset == 0
    }
}

impl<T> fmt::Debug for RelPtr<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let offset = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(self.offset)) };
        write!(f, "RelPtr(offset={})", offset)
    }
}

// SAFETY: RelPtr is just an offset value, it does not own anything.
unsafe impl<T: Send> Send for RelPtr<T> {}
unsafe impl<T: Sync> Sync for RelPtr<T> {}

#[derive(Copy, Clone, FromBytes, IntoBytes, KnownLayout, Immutable, Unaligned)]
#[repr(C, packed)]
pub struct RelSlice<T> {
    pub offset: i32,
    pub length: u32,
    pub _phantom: PhantomData<T>,
}

impl<T> RelSlice<T> {
    pub const EMPTY: Self = Self {
        offset: 0,
        length: 0,
        _phantom: PhantomData,
    };

    /// Sound for a `RelSlice` inside a `ChipDb`'s validated buffer, which keeps every non-empty
    /// range in bounds and aligned for `T`.
    #[inline]
    pub fn get(&self) -> &[T] {
        let self_addr = std::ptr::addr_of!(self.offset) as usize;
        let offset = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(self.offset)) };
        let length = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(self.length)) };
        if length == 0 {
            return &[];
        }
        let ptr = self_addr.wrapping_add(offset as isize as usize) as *const T;
        unsafe { std::slice::from_raw_parts(ptr, length as usize) }
    }

    #[inline]
    pub fn len(&self) -> usize {
        let length = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(self.length)) };
        length as usize
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T> fmt::Debug for RelSlice<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let offset = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(self.offset)) };
        let length = unsafe { std::ptr::read_unaligned(std::ptr::addr_of!(self.length)) };
        write!(f, "RelSlice(offset={}, length={})", offset, length)
    }
}

// SAFETY: RelSlice is just offset + length values, it does not own anything.
unsafe impl<T: Send> Send for RelSlice<T> {}
unsafe impl<T: Sync> Sync for RelSlice<T> {}
