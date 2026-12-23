//! Shared timing enums and classifications.

use derive_more::Display;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, Display)]
#[display(rename_all = "SCREAMING_SNAKE_CASE")]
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

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default, Display)]
#[display(rename_all = "UPPERCASE")]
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
