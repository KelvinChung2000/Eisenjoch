use std::collections::BTreeMap;

use serde::Deserialize;

use super::{MapFile, TechnologyError};
use crate::target::Picoseconds;

/// The delays of the cells that LUTs do not cover.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Timing {
    /// The delay of the net in front of a pin.
    net: Picoseconds,
    cells: BTreeMap<String, CellTiming>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CellTiming {
    /// Where the numbers come from.
    pub(crate) source: String,
    /// The inputs whose net has no delay.
    #[serde(default)]
    dedicated: Vec<String>,
    /// The time from the clock edge to each output.
    #[serde(default)]
    clock_to: BTreeMap<String, Picoseconds>,
    /// The time that an input needs before the clock edge.
    #[serde(default)]
    setup: BTreeMap<String, Picoseconds>,
    /// The delays from an input to an output, one for each bit of the output. Fewer
    /// delays belong to the highest bits. They include the net in front of the input.
    #[serde(default)]
    paths: BTreeMap<Pin, BTreeMap<String, Vec<Picoseconds>>>,
}

/// A port, or one bit of it.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Pin {
    pub(crate) port: String,
    pub(crate) bit: Option<u32>,
}

#[derive(Debug, thiserror::Error)]
#[error("`{0}` is not a pin. Write a port such as `CI`, or a bit such as `S[0]`.")]
pub(crate) struct NotAPin(String);

impl TryFrom<String> for Pin {
    type Error = NotAPin;

    fn try_from(text: String) -> Result<Self, NotAPin> {
        let Some((port, bit)) = text.split_once('[') else {
            return Ok(Self {
                port: text,
                bit: None,
            });
        };
        let bit = bit.strip_suffix(']').and_then(|bit| bit.parse().ok());
        match bit {
            Some(bit) => Ok(Self {
                port: port.to_owned(),
                bit: Some(bit),
            }),
            None => Err(NotAPin(text)),
        }
    }
}

impl Timing {
    /// Adds the nets to the paths, after a check that the cells have the pins.
    pub(super) fn of_cells(
        mut self,
        cells: &MapFile,
    ) -> Result<BTreeMap<String, CellTiming>, TechnologyError> {
        for (name, timing) in &mut self.cells {
            let cell = cells.modules.iter().find(|cell| cell.name == *name);
            let cell = cell.ok_or_else(|| TechnologyError::UnknownCell { cell: name.clone() })?;
            if let Some(port) = timing.ports().find(|port| cell.port(port).is_none()) {
                return Err(TechnologyError::UnknownPort {
                    cell: name.clone(),
                    port: port.to_owned(),
                });
            }
            for (input, outputs) in &mut timing.paths {
                if !timing.dedicated.contains(&input.port) {
                    let delays = outputs.values_mut().flatten();
                    delays.for_each(|delay| *delay = *delay + self.net);
                }
            }
        }
        Ok(self.cells)
    }
}

impl CellTiming {
    fn ports(&self) -> impl Iterator<Item = &str> {
        let outputs = self.paths.values().flat_map(BTreeMap::keys);
        let ports = self.dedicated.iter().chain(self.clock_to.keys());
        let ports = ports.chain(self.setup.keys()).chain(outputs);
        let inputs = self.paths.keys().map(|input| &input.port);
        ports.chain(inputs).map(String::as_str)
    }

    pub(crate) fn clock_to(&self, output: &str) -> Picoseconds {
        self.clock_to.get(output).copied().unwrap_or_default()
    }

    pub(crate) fn setup(&self, input: &str) -> Picoseconds {
        self.setup.get(input).copied().unwrap_or_default()
    }

    /// The inputs that have a path to `output`, with the delays to its highest bits.
    pub(crate) fn paths_to<'a>(
        &'a self,
        output: &'a str,
    ) -> impl Iterator<Item = (&'a Pin, &'a [Picoseconds])> {
        self.paths.iter().filter_map(move |(input, outputs)| {
            let delays = outputs.get(output)?;
            Some((input, delays.as_slice()))
        })
    }
}
