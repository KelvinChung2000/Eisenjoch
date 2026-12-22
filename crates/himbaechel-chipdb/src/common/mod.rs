//! Delay and timing types of the chip database.

mod delay;
mod timing_kinds;

pub use delay::{DelayPair, DelayQuad, DelayT};
pub use timing_kinds::{ClockEdge, TimingPortClass};
