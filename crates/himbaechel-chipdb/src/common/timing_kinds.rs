//! Shared timing enums and classifications.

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

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[repr(u8)]
pub enum ClockEdge {
    #[default]
    Rising = 0,
    Falling = 1,
}
