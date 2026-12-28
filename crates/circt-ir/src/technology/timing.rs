use std::ops::Range;
use std::path::PathBuf;

use super::condition::Condition;
use crate::cell::Setting;
use crate::target::Picoseconds;

/// The delays of a cell, with the net in front of an input included in its paths.
#[derive(Debug)]
pub(crate) struct CellTiming {
    /// The SDF file with the delays.
    pub(super) file: PathBuf,
    /// In the order of their spans, so that the order in the file cannot break a tie.
    pub(super) delays: Vec<CellDelay>,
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

/// The delays of a cell with known parameters. The longest one counts where a pin has
/// several.
pub(crate) struct CellDelays<'t> {
    timing: &'t CellTiming,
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
    pub(crate) fn with(&self, parameters: &[(String, Setting)]) -> Result<CellDelays<'_>, &str> {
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
            delays,
        })
    }
}

impl<'t> CellDelays<'t> {
    pub(crate) fn file(&self) -> &'t PathBuf {
        &self.timing.file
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

    /// The input and the output of each path to `output`.
    pub(crate) fn paths_to<'a>(
        &'a self,
        output: &'a str,
    ) -> impl Iterator<Item = (&'t Pin, &'t Pin, Picoseconds)> + 'a {
        self.delays
            .iter()
            .filter_map(move |entry| match &entry.span {
                Span::Path { input, output: pin } if pin.port == output => {
                    Some((input, pin, entry.delay))
                }
                _ => None,
            })
    }
}
