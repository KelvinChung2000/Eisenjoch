//! Delay types; every delay is i32 picoseconds.

use derive_more::{Add, Debug, Sub};
use std::fmt;

/// Delay value in picoseconds.
pub type DelayT = i32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Add, Sub)]
#[debug("DelayPair(min={min_delay}, max={max_delay})")]
pub struct DelayPair {
    pub min_delay: DelayT,
    pub max_delay: DelayT,
}

impl DelayPair {
    #[inline]
    pub const fn new(min_delay: DelayT, max_delay: DelayT) -> Self {
        Self {
            min_delay,
            max_delay,
        }
    }

    #[inline]
    pub const fn uniform(delay: DelayT) -> Self {
        Self {
            min_delay: delay,
            max_delay: delay,
        }
    }

    #[inline]
    pub const fn average(self) -> DelayT {
        i32::midpoint(self.min_delay, self.max_delay)
    }
}

impl fmt::Display for DelayPair {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.min_delay == self.max_delay {
            write!(f, "{}ps", self.min_delay)
        } else {
            write!(f, "{}-{}ps", self.min_delay, self.max_delay)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, Add)]
pub struct DelayQuad {
    pub rise: DelayPair,
    pub fall: DelayPair,
}

impl DelayQuad {
    #[inline]
    pub const fn new(rise: DelayPair, fall: DelayPair) -> Self {
        Self { rise, fall }
    }

    #[inline]
    pub const fn uniform_pair(pair: DelayPair) -> Self {
        Self {
            rise: pair,
            fall: pair,
        }
    }

    #[inline]
    pub const fn uniform(delay: DelayT) -> Self {
        let pair = DelayPair::uniform(delay);
        Self {
            rise: pair,
            fall: pair,
        }
    }

    #[inline]
    pub fn min_delay(self) -> DelayT {
        self.rise.min_delay.min(self.fall.min_delay)
    }

    #[inline]
    pub fn max_delay(self) -> DelayT {
        self.rise.max_delay.max(self.fall.max_delay)
    }

    #[inline]
    pub fn as_delay_pair(self) -> DelayPair {
        DelayPair::new(self.min_delay(), self.max_delay())
    }
}
