use serde::{Deserialize, Serialize};

use crate::target::{Blocks, Cost, Delay, Picoseconds, Sites};

/// A cost in LUTs of one width.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Point {
    pub(super) width: u32,
    pub(super) sites: f64,
    pub(super) delay: Delay,
}

/// How the cost of an operator grows with its width, as straight lines between points.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Curve(Vec<Point>);

impl Curve {
    /// Takes the points in the order of their widths. Without a width, there is no area.
    pub(super) fn through(points: &[Point]) -> Self {
        let first = points.first().expect("an operator has samples");
        let start = Point {
            width: 0,
            sites: 0.0,
            delay: first.delay,
        };
        Self([&[start], points].concat())
    }

    pub(super) fn at(&self, width: u32) -> Cost {
        let last = self.0.len() - 2;
        let line = self.0[1..].iter().position(|point| width <= point.width);
        let line = line.unwrap_or(last);
        let (from, to) = (self.0[line], self.0[line + 1]);
        let share = (f64::from(width) - f64::from(from.width)) / f64::from(to.width - from.width);
        let between = |from: f64, to: f64| (from + (to - from) * share).max(0.0);
        let delay = |from: Picoseconds, to: Picoseconds| {
            Picoseconds(between(from.0 as f64, to.0 as f64).round() as u64)
        };
        Cost {
            sites: whole(between(from.sites, to.sites)),
            blocks: Blocks::NONE,
            delay: Delay {
                lowest_bit: delay(from.delay.lowest_bit, to.delay.lowest_bit),
                carry: delay(from.delay.carry, to.delay.carry),
            },
        }
    }
}

/// The sites that hold this area.
pub(super) fn whole(area: f64) -> Sites {
    const ROUNDING: f64 = 1e-6;
    Sites((area - ROUNDING).ceil().max(0.0) as u64)
}
