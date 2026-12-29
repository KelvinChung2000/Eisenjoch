//! Region constraints for floorplanning.

use crate::common::IdString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Rect {
    /// Inclusive on both ends.
    pub fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }

    #[inline]
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }

    pub fn area(&self) -> i32 {
        (self.x1 - self.x0 + 1).max(0) * (self.y1 - self.y0 + 1).max(0)
    }
}

/// A named region constraint (pblock) that confines cells to one or more rectangles.
pub struct RegionConstraint {
    pub name: IdString,
    pub rects: Vec<Rect>,
}

impl RegionConstraint {
    pub fn new(name: IdString) -> Self {
        Self {
            name,
            rects: Vec::new(),
        }
    }

    #[inline]
    pub fn contains(&self, x: i32, y: i32) -> bool {
        self.rects.iter().any(|r| r.contains(x, y))
    }

    pub fn bounding_box(&self) -> Option<Rect> {
        self.rects.iter().copied().reduce(|a, b| Rect {
            x0: a.x0.min(b.x0),
            y0: a.y0.min(b.y0),
            x1: a.x1.max(b.x1),
            y1: a.y1.max(b.y1),
        })
    }
}
