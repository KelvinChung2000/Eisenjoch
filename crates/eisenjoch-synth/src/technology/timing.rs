use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::PathBuf;

use super::condition::Condition;
use crate::cell::Setting;
use crate::target::Picoseconds;

/// The delays of a net of general wires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct NetDelays {
    /// In the choice between constructions of an operator.
    pub(crate) general: Picoseconds,
    /// In the cover of the logic.
    pub(crate) in_cover: Picoseconds,
}

/// What the nets in front of the pins of cells belong to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetKind {
    /// An operator, before the cover. A pin with `lut_inputs` is behind a net.
    Operator,
    /// The cover of the logic.
    Cover,
}

/// The delays of a cell, without the nets in front of its inputs.
#[derive(Debug)]
pub(crate) struct CellTiming {
    /// The SDF file with the delays.
    pub(super) file: PathBuf,
    /// In the order of their spans, so that the order in the file cannot break a tie.
    pub(super) delays: Vec<CellDelay>,
    /// The most inputs of a LUT in front of the pins of a port.
    pub(super) lut_inputs: BTreeMap<String, usize>,
    /// The inputs that dedicated wires reach.
    pub(super) dedicated: BTreeSet<String>,
    pub(super) net_delays: NetDelays,
    /// The delay of each path in the cover of the logic, if not the one in the file.
    pub(super) cover_delay: Option<Picoseconds>,
}

/// A delay that a cell has if all conditions hold.
#[derive(Debug)]
pub(super) struct CellDelay {
    pub(super) conditions: Vec<Condition>,
    pub(super) span: Span,
    pub(super) delay: Picoseconds,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Span {
    ClockTo { output: Pin },
    Setup { input: String },
    Path { input: Pin, output: Pin },
}

/// A port, or one bit of it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Pin {
    pub(crate) port: String,
    pub(crate) bit: Option<u32>,
}

/// The delays of a cell with known parameters behind nets of one kind. The longest one
/// counts where a pin has several.
pub(crate) struct CellDelays<'t> {
    timing: &'t CellTiming,
    nets: NetKind,
    delays: Vec<&'t CellDelay>,
}

impl Pin {
    /// Reads a port such as `CI`, or a bit such as `S[0]`.
    pub(super) fn read(text: &str) -> Option<Self> {
        let (port, bit) = match text.split_once('[') {
            Some((port, bit)) => (port, Some(bit.strip_suffix(']')?.parse().ok()?)),
            None => (text, None),
        };
        let port = port.to_owned();
        Some(Self { port, bit })
    }

    /// The bits of a port with `width` bits, or `None` if it lacks the bit.
    pub(crate) fn bits(&self, width: u32) -> Option<Range<u32>> {
        match self.bit {
            None => Some(0..width),
            Some(bit) => (bit < width).then_some(bit..bit + 1),
        }
    }
}

impl CellTiming {
    /// The delays with these parameters, or the name of a parameter that is not set.
    pub(crate) fn with(
        &self,
        parameters: &[(String, Setting)],
        nets: NetKind,
    ) -> Result<CellDelays<'_>, &str> {
        let mut delays = Vec::new();
        for delay in &self.delays {
            let mut holds = true;
            for condition in &delay.conditions {
                holds &= condition.holds(parameters)?;
            }
            if holds {
                delays.push(delay);
            }
        }
        Ok(CellDelays {
            timing: self,
            nets,
            delays,
        })
    }
}

impl<'t> CellDelays<'t> {
    pub(crate) fn file(&self) -> &'t PathBuf {
        &self.timing.file
    }

    /// The most inputs of a LUT in front of the pins of `input`, if they take one.
    pub(crate) fn lut_inputs(&self, input: &str) -> Option<usize> {
        let lut_inputs = self.timing.lut_inputs.get(input).copied();
        lut_inputs.filter(|_| self.nets == NetKind::Cover)
    }

    fn net_in_front_of(&self, input: &str) -> Picoseconds {
        let net_delays = self.timing.net_delays;
        match self.nets {
            _ if self.timing.dedicated.contains(input) => Picoseconds(0),
            _ if self.lut_inputs(input).is_some() => Picoseconds(0),
            NetKind::Operator => net_delays.general,
            NetKind::Cover => net_delays.in_cover,
        }
    }

    /// The time from the clock edge to the pins of `output`.
    pub(crate) fn clock_to<'a>(
        &'a self,
        output: &'a str,
    ) -> impl Iterator<Item = (&'t Pin, Picoseconds)> + 'a {
        self.delays
            .iter()
            .filter_map(move |entry| match &entry.span {
                Span::ClockTo { output: pin } if pin.port == output => Some((pin, entry.delay)),
                _ => None,
            })
    }

    /// The time that `input` needs before the clock edge.
    pub(crate) fn setup(&self, input: &str) -> Picoseconds {
        let delays = self.delays.iter().filter_map(|entry| match &entry.span {
            Span::Setup { input: port } if port == input => Some(entry.delay),
            _ => None,
        });
        delays.max().unwrap_or_default()
    }

    /// The input and the output of each path to `output`, with the net in front of the input.
    pub(crate) fn paths_to<'a>(
        &'a self,
        output: &'a str,
    ) -> impl Iterator<Item = (&'t Pin, &'t Pin, Picoseconds)> + 'a {
        let in_cover = self.timing.cover_delay;
        let in_cover = in_cover.filter(|_| self.nets == NetKind::Cover);
        self.delays
            .iter()
            .filter_map(move |entry| match &entry.span {
                Span::Path { input, output: pin } if pin.port == output => {
                    let delay = in_cover.unwrap_or(entry.delay);
                    Some((input, pin, delay + self.net_in_front_of(&input.port)))
                }
                _ => None,
            })
    }
}
