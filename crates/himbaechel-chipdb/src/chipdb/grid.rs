//! Grid location type for FPGA placement.

use derive_more::{Debug, Display};

/// `z` is the slot within the tile.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug, Display)]
#[debug("Loc({x}, {y}, {z})")]
#[display("({x}, {y}, {z})")]
pub struct Loc {
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl Loc {
    #[inline]
    pub const fn new(x: i32, y: i32, z: i32) -> Self {
        Self { x, y, z }
    }

    /// Manhattan distance, ignoring z.
    #[inline]
    pub fn manhattan_distance(self, other: Self) -> i32 {
        (self.x - other.x).abs() + (self.y - other.y).abs()
    }
}
