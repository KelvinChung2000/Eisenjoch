use serde::Deserialize;

/// The shift registers of a technology, which one generic cell of any depth stands for.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Entry")]
pub(crate) struct ShiftRegister {
    /// The generic cell that a map file of the technology cuts into its own cells.
    pub(crate) cell: String,
    /// The smallest number of stages that is worth a cell. Flip-flops hold fewer.
    pub(crate) minimum: usize,
    /// Whether the cell can hold its stages at a clock edge.
    pub(crate) has_enable: bool,
    /// The values of a stage before the first clock edge, if the cell defines them.
    pub(crate) starts: Option<Starts>,
    pub(crate) tap: Tap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub(crate) enum Starts {
    #[serde(rename = "0")]
    Low,
    #[serde(rename = "1")]
    High,
    /// Each stage has its own value.
    #[serde(rename = "01")]
    Any,
}

/// The stage that the output shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum Tap {
    /// The last one.
    Fixed,
    /// The one that an input selects.
    Variable,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    cell: String,
    minimum: usize,
    enable: bool,
    starts: Option<Starts>,
    tap: Tap,
}

#[derive(Debug, thiserror::Error)]
#[error("The smallest shift register has {0} stages, which flip-flops hold as well. Give `minimum` at least 2.")]
struct TooShort(usize);

impl TryFrom<Entry> for ShiftRegister {
    type Error = TooShort;

    fn try_from(entry: Entry) -> Result<Self, TooShort> {
        match entry.minimum {
            minimum @ 0..=1 => Err(TooShort(minimum)),
            minimum => Ok(Self {
                cell: entry.cell,
                minimum,
                has_enable: entry.enable,
                starts: entry.starts,
                tap: entry.tap,
            }),
        }
    }
}

impl ShiftRegister {
    /// Whether a stage can have the value `start` before the first clock edge. A stage
    /// without one takes any value.
    pub(crate) fn can_start_with(&self, start: Option<bool>) -> bool {
        match (start, self.starts) {
            (None, _) | (Some(_), Some(Starts::Any)) => true,
            (Some(start), Some(Starts::Low)) => !start,
            (Some(start), Some(Starts::High)) => start,
            (Some(_), None) => false,
        }
    }
}
