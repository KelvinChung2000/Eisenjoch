//! Shared timing enums and classifications.

use std::fmt;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[repr(u8)]
pub enum TimingPortClass {
    #[default]
    Combinational = 0,
    /// Data, enable or reset.
    RegisterInput = 1,
    RegisterOutput = 2,
    ClockInput = 3,
    GenClock = 4,
    Ignore = 5,
}

impl fmt::Display for TimingPortClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Combinational => write!(f, "COMBINATIONAL"),
            Self::RegisterInput => write!(f, "REGISTER_INPUT"),
            Self::RegisterOutput => write!(f, "REGISTER_OUTPUT"),
            Self::ClockInput => write!(f, "CLOCK_INPUT"),
            Self::GenClock => write!(f, "GEN_CLOCK"),
            Self::Ignore => write!(f, "IGNORE"),
        }
    }
}

impl TimingPortClass {
    #[inline]
    pub fn is_register(self) -> bool {
        matches!(self, Self::RegisterInput | Self::RegisterOutput)
    }

    #[inline]
    pub fn is_clock(self) -> bool {
        matches!(self, Self::ClockInput | Self::GenClock)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[repr(u8)]
pub enum ClockEdge {
    #[default]
    Rising = 0,
    Falling = 1,
}

impl ClockEdge {
    #[inline]
    pub fn opposite(self) -> Self {
        match self {
            Self::Rising => Self::Falling,
            Self::Falling => Self::Rising,
        }
    }
}

impl fmt::Display for ClockEdge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Rising => write!(f, "RISING"),
            Self::Falling => write!(f, "FALLING"),
        }
    }
}
