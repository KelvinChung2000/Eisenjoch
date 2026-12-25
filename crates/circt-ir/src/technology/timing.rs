use std::collections::BTreeMap;

use serde::Deserialize;

use super::{MapFile, ModuleHeader, TechnologyError};
use crate::cell::Setting;
use crate::target::Picoseconds;

/// The delays of the cells that LUTs do not cover.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Timing {
    /// The delay of the net in front of a pin.
    net: Picoseconds,
    cells: BTreeMap<String, CellEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CellEntry {
    /// Where the numbers come from.
    source: String,
    /// The inputs whose net has no delay.
    #[serde(default)]
    dedicated: Vec<String>,
    #[serde(default)]
    clock_to: BTreeMap<String, Picoseconds>,
    #[serde(default)]
    setup: BTreeMap<String, Picoseconds>,
    #[serde(default)]
    paths: BTreeMap<Pin, BTreeMap<String, Delays>>,
    /// Delays that only some parameters have.
    #[serde(default)]
    cases: Vec<Case>,
}

/// The delays of a cell with one of the given values for each parameter. All cells
/// have a case without parameters.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    when: BTreeMap<String, Vec<Value>>,
    /// The time from the clock edge to each output.
    #[serde(default)]
    clock_to: BTreeMap<String, Picoseconds>,
    /// The time that an input needs before the clock edge.
    #[serde(default)]
    setup: BTreeMap<String, Picoseconds>,
    /// The delays from an input to an output. They include the net in front of the input.
    #[serde(default)]
    paths: BTreeMap<Pin, BTreeMap<String, Delays>>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum Value {
    Integer(u64),
    Text(String),
}

/// The delays of a path to the bits of an output.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub(crate) enum Delays {
    Same(Picoseconds),
    /// Fewer delays than bits belong to the highest bits.
    ByBit(Vec<Picoseconds>),
}

#[derive(Debug)]
pub(crate) struct CellTiming {
    pub(crate) source: String,
    cases: Vec<Case>,
}

/// The delays of a cell with known parameters. The longest one counts where several
/// cases have a delay for a pin.
pub(crate) struct CellDelays<'t> {
    pub(crate) source: &'t str,
    cases: Vec<&'t Case>,
}

/// A port, or one bit of it. In a manifest, `*` and `?` can stand for a part of the name.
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
    /// Adds the nets to the paths, after a check that the cells have the pins and the
    /// parameters.
    pub(super) fn of_cells(
        self,
        cells: &MapFile,
    ) -> Result<BTreeMap<String, CellTiming>, TechnologyError> {
        let net = self.net;
        let entries = self.cells.into_iter();
        let timings = entries.map(|(name, entry)| {
            let cell = cells.modules.iter().find(|cell| cell.name == name);
            let cell = cell.ok_or_else(|| TechnologyError::UnknownCell { cell: name.clone() })?;
            Ok((name, entry.of_cell(cell, net)?))
        });
        timings.collect()
    }
}

impl CellEntry {
    fn of_cell(self, cell: &ModuleHeader, net: Picoseconds) -> Result<CellTiming, TechnologyError> {
        let mut cases = self.cases;
        cases.push(Case {
            when: BTreeMap::new(),
            clock_to: self.clock_to,
            setup: self.setup,
            paths: self.paths,
        });
        let cases = cases.into_iter().map(|case| case.with_ports_of(cell));
        let mut cases = cases.collect::<Vec<_>>();
        check_names(&cases, &self.dedicated, cell)?;
        for (input, outputs) in cases.iter_mut().flat_map(|case| &mut case.paths) {
            if !self.dedicated.contains(&input.port) {
                outputs.values_mut().for_each(|delays| delays.add(net));
            }
        }
        Ok(CellTiming {
            source: self.source,
            cases,
        })
    }
}

fn check_names(
    cases: &[Case],
    dedicated: &[String],
    cell: &ModuleHeader,
) -> Result<(), TechnologyError> {
    let ports = cases.iter().flat_map(Case::ports);
    let mut ports = ports.chain(dedicated.iter().map(String::as_str));
    if let Some(port) = ports.find(|port| cell.port(port).is_none()) {
        return Err(TechnologyError::UnknownPort {
            cell: cell.name.clone(),
            port: port.to_owned(),
        });
    }
    let mut parameters = cases.iter().flat_map(|case| case.when.keys());
    if let Some(parameter) = parameters.find(|name| !cell.parameters.contains(name)) {
        return Err(TechnologyError::UnknownParameter {
            cell: cell.name.clone(),
            parameter: parameter.clone(),
        });
    }
    Ok(())
}

/// The ports of a cell that `name` stands for, where `*` stands for any text and `?` for
/// one character. A name without a port stays, for the check behind it.
fn ports_like(cell: &ModuleHeader, name: &str) -> Vec<String> {
    let pattern = glob::Pattern::new(name);
    let ports = cell.ports.iter().map(|port| port.name.clone());
    let ports = ports.filter(|port| pattern.as_ref().is_ok_and(|pattern| pattern.matches(port)));
    let ports: Vec<_> = ports.collect();
    match ports.is_empty() {
        true => vec![name.to_owned()],
        false => ports,
    }
}

fn with_ports_of<D: Clone>(
    cell: &ModuleHeader,
    delays: BTreeMap<String, D>,
) -> BTreeMap<String, D> {
    let delays = delays.into_iter().flat_map(|(name, delay)| {
        let ports = ports_like(cell, &name).into_iter();
        ports.map(move |port| (port, delay.clone()))
    });
    delays.collect()
}

impl Case {
    /// The case with a delay for each port that a name stands for.
    fn with_ports_of(self, cell: &ModuleHeader) -> Self {
        let paths = self.paths.into_iter().flat_map(|(input, outputs)| {
            let outputs = with_ports_of(cell, outputs);
            let ports = ports_like(cell, &input.port).into_iter();
            ports.map(move |port| {
                let bit = input.bit;
                (Pin { port, bit }, outputs.clone())
            })
        });
        Self {
            when: self.when,
            clock_to: with_ports_of(cell, self.clock_to),
            setup: with_ports_of(cell, self.setup),
            paths: paths.collect(),
        }
    }

    fn ports(&self) -> impl Iterator<Item = &str> {
        let outputs = self.paths.values().flat_map(BTreeMap::keys);
        let ports = self.clock_to.keys().chain(self.setup.keys()).chain(outputs);
        let inputs = self.paths.keys().map(|input| &input.port);
        ports.chain(inputs).map(String::as_str)
    }
}

impl Value {
    fn is(&self, setting: &Setting) -> bool {
        match (self, setting) {
            (Self::Integer(value), Setting::Integer(constant)) => {
                constant.value() == (*value).into()
            }
            (Self::Text(value), Setting::Text(text)) => value == text,
            _ => false,
        }
    }
}

impl Delays {
    fn add(&mut self, net: Picoseconds) {
        let delays = match self {
            Self::Same(delay) => std::slice::from_mut(delay),
            Self::ByBit(delays) => delays,
        };
        for delay in delays {
            *delay = *delay + net;
        }
    }
}

impl CellTiming {
    /// The delays with these parameters, or the name of a parameter that is not set.
    pub(crate) fn with(&self, parameters: &[(String, Setting)]) -> Result<CellDelays<'_>, &str> {
        let mut cases = Vec::new();
        for case in &self.cases {
            let mut holds = true;
            for (name, values) in &case.when {
                let setting = parameters.iter().find(|(parameter, _)| parameter == name);
                let (_, setting) = setting.ok_or(name.as_str())?;
                holds &= values.iter().any(|value| value.is(setting));
            }
            if holds {
                cases.push(case);
            }
        }
        Ok(CellDelays {
            source: &self.source,
            cases,
        })
    }
}

impl<'t> CellDelays<'t> {
    pub(crate) fn clock_to(&self, output: &str) -> Picoseconds {
        let delays = self
            .cases
            .iter()
            .filter_map(|case| case.clock_to.get(output));
        delays.copied().max().unwrap_or_default()
    }

    pub(crate) fn setup(&self, input: &str) -> Picoseconds {
        let delays = self.cases.iter().filter_map(|case| case.setup.get(input));
        delays.copied().max().unwrap_or_default()
    }

    /// The inputs that have a path to `output`.
    pub(crate) fn paths_to<'a>(
        &'a self,
        output: &'a str,
    ) -> impl Iterator<Item = (&'t Pin, &'t Delays)> + 'a {
        let paths = self.cases.iter().flat_map(|case| &case.paths);
        paths.filter_map(move |(input, outputs)| Some((input, outputs.get(output)?)))
    }
}
