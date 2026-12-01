//! Packed identifier types for BELs, wires, and PIPs.
//!
//! Each identifier packs a (tile: i32, index: i32) pair into a single u64
//! for fast hashing and comparison. The high 32 bits store the tile index
//! and the low 32 bits store the element index within that tile.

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
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
        #[repr(transparent)]
        pub struct $name(u64);

        impl $name {
            /// Sentinel value representing an invalid/unset identifier.
            /// Uses tile = -1 (0xFFFFFFFF) and index = 0.
            pub const INVALID: Self = Self(pack(-1, 0));

            /// Create a new identifier from tile and index.
            #[inline]
            pub const fn new(tile: i32, index: i32) -> Self {
                Self(pack(tile, index))
            }

            /// Get the tile index (high 32 bits).
            #[inline]
            pub const fn tile(self) -> i32 {
                unpack_tile(self.0)
            }

            /// Get the element index within the tile (low 32 bits).
            #[inline]
            pub const fn index(self) -> i32 {
                unpack_index(self.0)
            }

            /// Returns true if this identifier is valid (tile != -1).
            #[inline]
            pub const fn is_valid(self) -> bool {
                self.tile() != -1
            }

            /// Get the raw packed u64 value.
            #[inline]
            pub const fn raw(self) -> u64 {
                self.0
            }

            /// Create from a raw packed u64 value.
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
    /// A BEL (Basic Element of Logic) identifier.
    ///
    /// Packs tile and index into a single u64 for efficient storage and hashing.
    BelId
}

define_packed_id! {
    /// A wire identifier.
    ///
    /// Packs tile and index into a single u64 for efficient storage and hashing.
    WireId
}

define_packed_id! {
    /// A PIP (Programmable Interconnect Point) identifier.
    ///
    /// Packs tile and index into a single u64 for efficient storage and hashing.
    PipId
}

/// A [`WireId`] packed into 32 bits by [`DenseWires`]. Ordering agrees with
/// [`WireId::raw`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DenseWire(u32);

impl DenseWire {
    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }
}

/// Packs every tile wire of one chipdb as `tile << index_bits | index`,
/// with `index_bits` wide enough for the largest tile type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DenseWires {
    tiles: i32,
    index_bits: u32,
}

impl DenseWires {
    /// Panics when `tiles` tiles of up to `max_tile_wires` wires each need
    /// more than 32 bits.
    pub fn new(tiles: i32, max_tile_wires: usize) -> Self {
        let max_index = u32::try_from(max_tile_wires.saturating_sub(1))
            .expect("a tile has at most u32::MAX wires");
        let index_bits = u32::BITS - max_index.leading_zeros();
        let tile_count = u64::try_from(tiles).expect("the tile count is non-negative");
        assert!(
            tile_count << index_bits <= 1 << u32::BITS,
            "{tiles} tiles of up to {max_tile_wires} wires fit a 32-bit dense wire"
        );
        Self { tiles, index_bits }
    }

    #[inline]
    pub fn dense(self, wire: WireId) -> DenseWire {
        let (tile, index) = (wire.tile(), wire.index());
        assert!(
            (0..self.tiles).contains(&tile) && index >= 0 && (index as u32) >> self.index_bits == 0,
            "{wire:?} is a tile wire of this chipdb"
        );
        DenseWire(((tile as u32) << self.index_bits) | index as u32)
    }

    #[inline]
    pub fn wire(self, dense: DenseWire) -> WireId {
        let index_mask = (1u32 << self.index_bits) - 1;
        WireId::new(
            (dense.0 >> self.index_bits) as i32,
            (dense.0 & index_mask) as i32,
        )
    }
}

#[derive(Debug)]
struct TileOffsets {
    starts: Box<[u32]>,
}

impl TileOffsets {
    fn new(counts: impl Iterator<Item = usize>) -> Self {
        let mut starts = vec![0u32];
        let mut total = 0u32;
        for count in counts {
            total = u32::try_from(count)
                .ok()
                .and_then(|count| total.checked_add(count))
                .expect("a chipdb has at most u32::MAX elements of one kind");
            starts.push(total);
        }
        Self {
            starts: starts.into_boxed_slice(),
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.starts[self.starts.len() - 1] as usize
    }

    #[inline]
    fn flat(&self, tile: i32, index: i32) -> u32 {
        let tile = usize::try_from(tile).expect("the tile is non-negative");
        let (start, end) = (self.starts[tile], self.starts[tile + 1]);
        let index = u32::try_from(index).expect("the element index is non-negative");
        assert!(index < end - start, "element {index} of tile {tile} exists");
        start + index
    }

    #[inline]
    fn element(&self, flat: u32) -> (i32, i32) {
        let tile = self.starts.partition_point(|&start| start <= flat) - 1;
        assert!(tile + 1 < self.starts.len(), "flat element {flat} exists");
        (tile as i32, (flat - self.starts[tile]) as i32)
    }
}

/// A tile wire numbered by [`FlatWires`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FlatWire(u32);

impl FlatWire {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }
}

/// Numbers every tile wire of one chipdb `0..len()` in [`WireId::raw`] order.
#[derive(Debug)]
pub struct FlatWires(TileOffsets);

impl FlatWires {
    pub fn new(tile_wire_counts: impl Iterator<Item = usize>) -> Self {
        Self(TileOffsets::new(tile_wire_counts))
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Panics when `wire` is not a tile wire of this chipdb.
    #[inline]
    pub fn flat(&self, wire: WireId) -> FlatWire {
        FlatWire(self.0.flat(wire.tile(), wire.index()))
    }
}

/// A pip numbered by [`FlatPips`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FlatPip(u32);

impl FlatPip {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }
}

/// Numbers every pip of one chipdb `0..len()` in [`PipId::raw`] order.
#[derive(Debug)]
pub struct FlatPips(TileOffsets);

impl FlatPips {
    pub fn new(tile_pip_counts: impl Iterator<Item = usize>) -> Self {
        Self(TileOffsets::new(tile_pip_counts))
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Panics when `pip` is not a pip of this chipdb.
    #[inline]
    pub fn flat(&self, pip: PipId) -> FlatPip {
        FlatPip(self.0.flat(pip.tile(), pip.index()))
    }

    /// Panics when `flat` is out of range.
    #[inline]
    pub fn pip(&self, flat: FlatPip) -> PipId {
        let (tile, index) = self.0.element(flat.0);
        PipId::new(tile, index)
    }
}
