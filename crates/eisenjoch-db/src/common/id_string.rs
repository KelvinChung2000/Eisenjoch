//! Thread-safe string interning: an [`IdString`] is an i32 handle into an [`IdStringPool`].

use std::fmt;
use std::num::NonZeroUsize;

use lasso::{Capacity, Key, Spur, ThreadedRodeo};

/// Index 0 is the empty string.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct IdString(pub i32);

impl IdString {
    pub const EMPTY: Self = Self(0);

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub const fn index(self) -> i32 {
        self.0
    }
}

impl fmt::Debug for IdString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "IdString({})", self.0)
    }
}

#[derive(Default)]
pub struct IdStringPool {
    interner: ThreadedRodeo,
}

impl IdStringPool {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(strings: usize, bytes: usize) -> Self {
        let bytes = NonZeroUsize::new(bytes.max(1)).expect("bytes.max(1) is non-zero");
        Self {
            interner: ThreadedRodeo::with_capacity(Capacity::new(strings, bytes)),
        }
    }

    /// Returns the existing handle when already interned, and [`IdString::EMPTY`] for "".
    pub fn intern(&self, s: &str) -> IdString {
        if s.is_empty() {
            return IdString::EMPTY;
        }
        IdString(self.interner.get_or_intern(s).into_usize() as i32 + 1)
    }

    pub fn lookup(&self, id: IdString) -> Option<&str> {
        if id.is_empty() {
            return Some("");
        }
        let key = usize::try_from(id.0).ok()? - 1;
        self.interner.try_resolve(&Spur::try_from_usize(key)?)
    }

    /// Includes the empty string at index 0.
    pub fn len(&self) -> usize {
        self.interner.len() + 1
    }

    /// True when only the empty string exists.
    pub fn is_empty(&self) -> bool {
        self.interner.is_empty()
    }
}

impl fmt::Debug for IdStringPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IdStringPool")
            .field("count", &self.len())
            .finish()
    }
}

pub trait IntoIdString {
    fn into_id(self, pool: &IdStringPool) -> IdString;
}

impl IntoIdString for &str {
    fn into_id(self, pool: &IdStringPool) -> IdString {
        pool.intern(self)
    }
}

impl IntoIdString for IdString {
    fn into_id(self, _pool: &IdStringPool) -> IdString {
        self
    }
}

impl IntoIdString for &String {
    fn into_id(self, pool: &IdStringPool) -> IdString {
        pool.intern(self.as_str())
    }
}
