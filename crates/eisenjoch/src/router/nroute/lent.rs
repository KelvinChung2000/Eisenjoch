//! A scratch that one search per thread borrows, and that keeps its memory between them.

use std::cell::RefCell;
use std::ops::{Deref, DerefMut};
use std::thread::LocalKey;

pub(super) enum Slot<T> {
    Unallocated,
    Idle(Box<T>),
    Lent,
}

/// The scratch of `slot`, which gets it back on drop.
pub(super) struct Lent<T: 'static> {
    slot: &'static LocalKey<RefCell<Slot<T>>>,
    scratch: Option<Box<T>>,
}

impl<T: Default> Lent<T> {
    /// Panics while another search on this thread holds the scratch.
    pub(super) fn take(slot: &'static LocalKey<RefCell<Slot<T>>>) -> Self {
        let scratch = match slot.replace(Slot::Lent) {
            Slot::Lent => panic!("one search per thread holds the scratch"),
            Slot::Idle(scratch) => scratch,
            Slot::Unallocated => Box::default(),
        };
        Self {
            slot,
            scratch: Some(scratch),
        }
    }
}

impl<T> Deref for Lent<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        self.scratch
            .as_deref()
            .expect("the scratch is lent until drop")
    }
}

impl<T> DerefMut for Lent<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        self.scratch
            .as_deref_mut()
            .expect("the scratch is lent until drop")
    }
}

impl<T> Drop for Lent<T> {
    fn drop(&mut self) {
        if let Some(scratch) = self.scratch.take() {
            let slot = self.slot.replace(Slot::Idle(scratch));
            assert!(
                matches!(slot, Slot::Lent),
                "the scratch comes back to the thread that lent it"
            );
        }
    }
}
