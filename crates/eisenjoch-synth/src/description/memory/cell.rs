use serde::{Deserialize, Serialize};

use crate::target::{Blocks, Footprint};

/// A generic memory cell, with what its ports do for each value of their options.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MemoryCell {
    pub(crate) name: String,
    pub(crate) shapes: Vec<MemoryShape>,
    /// The number of clock pins that several ports use.
    pub(crate) shared_clocks: usize,
    pub(crate) groups: Vec<PortGroup>,
    /// The parameter with the words that the cell starts with, the first one in the lowest
    /// bits. A cell without it holds no contents.
    pub(crate) contents: Option<String>,
}

/// A depth and a width that the cell can take.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct MemoryShape {
    pub(crate) parameters: Vec<(String, u32)>,
    pub(crate) address_bits: u32,
    pub(crate) width: u32,
    /// The bits of a word that one write enable covers.
    pub(crate) lane: u32,
    pub(crate) footprint: Footprint,
}

impl MemoryShape {
    /// The blocks of the cells that hold `depth` words of `width` bits.
    pub(crate) fn blocks(&self, depth: u64, width: u32) -> Blocks {
        let rows = depth.div_ceil(1 << self.address_bits);
        self.footprint.blocks * (rows * u64::from(width.div_ceil(self.width)))
    }
}

/// Ports that do the same.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PortGroup {
    pub(crate) ports: Vec<PortPins>,
    pub(crate) variants: Vec<PortVariant>,
}

impl PortGroup {
    pub(crate) fn writes(&self) -> bool {
        self.ports[0].write.is_some()
    }
}

/// The names that a port has in the description and in the map file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PortPins {
    pub(crate) address: String,
    pub(crate) clock: Option<String>,
    /// Holds the output and blocks the write.
    pub(crate) enable: Option<String>,
    pub(crate) write: Option<WritePins>,
    pub(crate) read: Option<ReadPins>,
    pub(crate) options: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WritePins {
    pub(crate) data: String,
    pub(crate) enables: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ReadPins {
    pub(crate) data: String,
    /// Holds the output, but does not block the write.
    pub(crate) enable: Option<String>,
    pub(crate) reset: Option<String>,
    pub(crate) reset_value: Option<String>,
    pub(crate) start: Option<String>,
}

/// What a port does for one combination of its options.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PortVariant {
    /// The values of [`PortPins::options`].
    pub(crate) options: Vec<u32>,
    pub(crate) clock: Option<ClockPin>,
    pub(crate) read: Option<ReadKind>,
    /// What a read of each group finds where this port writes at the same time.
    pub(crate) shown: Vec<Shown>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ClockPin {
    pub(crate) edge: ClockEdge,
    /// The index of the pin among those that several ports use.
    pub(crate) shared: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClockEdge {
    Rising,
    Falling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadKind {
    Asynchronous,
    Synchronous(SyncOutput),
}

impl ReadKind {
    pub(crate) fn output(self) -> Option<SyncOutput> {
        match self {
            Self::Asynchronous => None,
            Self::Synchronous(output) => Some(output),
        }
    }
}

/// The register at the output of a port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyncOutput {
    pub(crate) during_write: ReadDuringWrite,
    pub(crate) start: RegisterValue,
    pub(crate) reset: Option<SyncReset>,
}

/// What a read returns when the same port writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadDuringWrite {
    Undefined,
    NoChange,
    New,
    Old,
    /// The new value where every lane is written, and an undefined one elsewhere.
    NewOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RegisterValue {
    Undefined,
    Zero,
    /// A parameter of the cell gives the value.
    Any,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SyncReset {
    pub(crate) value: RegisterValue,
    pub(crate) gate: ResetGate,
    /// Whether the port does not write while it resets its output.
    pub(crate) blocks_write: bool,
}

/// The enable that a reset needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResetGate {
    None,
    PortEnable,
    ReadEnable,
}

/// What a read finds at an address that another port writes at the same time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    Undefined,
    Old,
    New,
}

impl PortPins {
    /// Which pins the port has.
    pub(super) fn form(&self) -> [bool; 9] {
        let read = |has: fn(&ReadPins) -> bool| self.read.as_ref().is_some_and(has);
        [
            self.clock.is_some(),
            self.enable.is_some(),
            self.write.is_some(),
            self.read.is_some(),
            read(|read| read.enable.is_some()),
            read(|read| read.reset.is_some()),
            read(|read| read.reset_value.is_some()),
            read(|read| read.start.is_some()),
            !self.options.is_empty(),
        ]
    }
}

impl PortVariant {
    /// Whether whoever can use `other` can use this variant as well.
    fn covers(&self, other: &Self) -> bool {
        let shown = self.shown.iter().zip(&other.shown);
        self.clock == other.clock
            && shown
                .into_iter()
                .all(|(own, other)| own == other || *other == Shown::Undefined)
            && match (&self.read, &other.read) {
                (Some(ReadKind::Synchronous(own)), Some(ReadKind::Synchronous(other))) => {
                    own.covers(other)
                }
                (own, other) => own == other,
            }
    }
}

impl SyncOutput {
    fn covers(&self, other: &Self) -> bool {
        let during_write = match other.during_write {
            ReadDuringWrite::Undefined => true,
            ReadDuringWrite::NewOnly => {
                matches!(
                    self.during_write,
                    ReadDuringWrite::New | ReadDuringWrite::NewOnly
                )
            }
            known => self.during_write == known,
        };
        during_write && self.start == other.start && self.reset == other.reset
    }
}

/// Removes the variants that promise nothing beyond an earlier one.
pub(super) fn without_covered(variants: Vec<PortVariant>) -> Vec<PortVariant> {
    let mut kept: Vec<PortVariant> = Vec::new();
    for variant in variants {
        if !kept.iter().any(|known| known.covers(&variant)) {
            kept.push(variant);
        }
    }
    kept
}
