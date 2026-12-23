//! BEL, wire and PIP ids packing `(tile, index)` into one u64: tile high, index low.

use std::fmt;

#[inline]
const fn pack(tile: i32, index: i32) -> u64 {
    ((tile as u32 as u64) << 32) | (index as u32 as u64)
}

#[inline]
const fn unpack_tile(packed: u64) -> i32 {
    (packed >> 32) as u32 as i32
}

#[inline]
const fn unpack_index(packed: u64) -> i32 {
    packed as u32 as i32
}

macro_rules! define_packed_id {
    (
        $(#[$meta:meta])*
        $name:ident
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
        #[repr(transparent)]
        pub struct $name(u64);

        impl $name {
            /// Sentinel: tile -1, index 0.
            pub const INVALID: Self = Self(pack(-1, 0));

            #[inline]
            pub const fn new(tile: i32, index: i32) -> Self {
                Self(pack(tile, index))
            }

            #[inline]
            pub const fn tile(self) -> i32 {
                unpack_tile(self.0)
            }

            #[inline]
            pub const fn index(self) -> i32 {
                unpack_index(self.0)
            }

            /// `tile != -1`.
            #[inline]
            pub const fn is_valid(self) -> bool {
                self.tile() != -1
            }

            #[inline]
            pub const fn raw(self) -> u64 {
                self.0
            }

            #[inline]
            pub const fn from_raw(raw: u64) -> Self {
                Self(raw)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                if self.is_valid() {
                    write!(f, "{}(tile={}, index={})", stringify!($name), self.tile(), self.index())
                } else {
                    write!(f, "{}(INVALID)", stringify!($name))
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                if self.is_valid() {
                    write!(f, "{}:{}", self.tile(), self.index())
                } else {
                    write!(f, "<invalid>")
                }
            }
        }
    };
}

define_packed_id! {
    BelId
}

define_packed_id! {
    WireId
}

define_packed_id! {
    PipId
}
