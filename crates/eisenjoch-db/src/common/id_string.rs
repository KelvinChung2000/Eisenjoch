//! Thread-safe string interning: an [`IdString`] is an i32 handle into an [`IdStringPool`].

use lasso::{Key, Spur, ThreadedRodeo};
use std::fmt;

trait InternerBackend {
    fn new() -> Self
    where
        Self: Sized;

    fn intern(&self, s: &str) -> usize;

    fn resolve(&self, key: usize) -> Option<&str>;

    fn len(&self) -> usize;
}

struct LassoBackend {
    interner: ThreadedRodeo,
}

impl InternerBackend for LassoBackend {
    fn new() -> Self {
        Self {
            interner: ThreadedRodeo::new(),
        }
    }

    fn intern(&self, s: &str) -> usize {
        let spur = self.interner.get_or_intern(s);
        spur.into_usize()
    }

    fn resolve(&self, key: usize) -> Option<&str> {
        let spur = Spur::try_from_usize(key)?;
        self.interner.try_resolve(&spur)
    }

    fn len(&self) -> usize {
        self.interner.len()
    }
}

type Backend = LassoBackend;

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

pub struct IdStringPool {
    backend: Backend,
}

impl IdStringPool {
    pub fn new() -> Self {
        Self {
            backend: Backend::new(),
        }
    }

    /// Returns the existing handle when already interned, and [`IdString::EMPTY`] for "".
    pub fn intern(&self, s: &str) -> IdString {
        if s.is_empty() {
            return IdString::EMPTY;
        }

        let key = self.backend.intern(s);
        IdString(key as i32 + 1)
    }

    pub fn lookup(&self, id: IdString) -> Option<&str> {
        if id.is_empty() {
            return Some("");
        }

        if id.0 <= 0 {
            return None;
        }

        let key_idx = id.0 as usize - 1;
        self.backend.resolve(key_idx)
    }

    /// Includes the empty string at index 0.
    pub fn len(&self) -> usize {
        self.backend.len() + 1
    }

    /// True when only the empty string exists.
    pub fn is_empty(&self) -> bool {
        self.len() <= 1
    }
}

impl Default for IdStringPool {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for IdStringPool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let count = self.len();
        f.debug_struct("IdStringPool")
            .field("count", &count)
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
