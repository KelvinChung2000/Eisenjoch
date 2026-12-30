use std::collections::BTreeMap;
use std::path::Path;

use sdf::number::format_whole;
use sdf::{
    Cond, DelayCond, DelayMode, Delval, Entry, Iopath, LimitCheck, LimitCheckKind, Number,
    ParseOptions, Timescale, Values,
};

use super::attributes::DEDICATED;
use super::condition::{Comparison, Condition, Value};
use super::timing::{CellDelay, CellTiming, Pin, Span};
use super::{BlackBox, MapFile, ModuleHeader, NetDelays, TechnologyError};
use crate::target::Picoseconds;

const FEMTOSECONDS_IN_A_PICOSECOND: u64 = 1000;

/// What is wrong with the delays of a cell.
#[derive(Debug, thiserror::Error)]
pub enum DelayFault {
    #[error("The cell file does not declare the cell. Add a black box with its ports.")]
    UnknownCell,
    #[error("The delays belong to the instance `{0}`. Write `(INSTANCE *)`, because they count for all instances.")]
    Instance(String),
    #[error("`{0}` is not a pin. Write a port such as `CI`, or a bit such as `S[0]`.")]
    NotAPin(String),
    #[error("The cell has no port `{0}`. Name one of the ports in the cell file.")]
    UnknownPort(String),
    #[error("The setup time of `{0}` belongs to one bit. Give the port one setup time for all its bits.")]
    SetupOfBit(String),
    #[error("The condition `{0}` is not supported. Compare parameters with integers or words by `==`, and combine that with `&&`, `||` and parentheses.")]
    Condition(String),
    #[error("The cell has no parameter `{parameter}`, which the condition `{condition}` names. Name one of the parameters in the cell file.")]
    UnknownParameter {
        parameter: String,
        condition: String,
    },
    #[error("The condition `{condition}` compares with the parameter `{parameter}`. Compare with a value.")]
    ComparedParameters {
        parameter: String,
        condition: String,
    },
    #[error("`{0}` has no single delay in whole ps. Give it one number, such as `(427)`.")]
    NoSingleDelay(String),
    #[error("`{0}` is not supported. Write an absolute `IOPATH` without `RETAIN` and `CONDELSE`, or a `SETUP`.")]
    Unsupported(String),
}

/// Reads the delays of the cells from an SDF file.
pub(super) fn read(
    path: &Path,
    net_delays: NetDelays,
    cells: &MapFile,
    facts: &BTreeMap<String, BlackBox>,
) -> Result<BTreeMap<String, CellTiming>, TechnologyError> {
    let text = std::fs::read_to_string(path).map_err(|source| TechnologyError::Read {
        path: path.to_owned(),
        source,
    })?;
    let file = sdf::parse_sdf(&text, &ParseOptions::default()).map_err(|source| {
        TechnologyError::DelayFile {
            path: path.to_owned(),
            source: Box::new(source),
        }
    })?;
    let timescale = file.header.timescale;
    let timescale = timescale.ok_or_else(|| TechnologyError::NoTimescale {
        path: path.to_owned(),
    })?;
    let timings = file.cells.iter().map(|(name, instances)| {
        let cell = cells.modules.iter().find(|cell| cell.name == *name);
        let cell = cell.ok_or(DelayFault::UnknownCell);
        let read = cell.and_then(|cell| {
            let reader = Reader { cell, timescale };
            Ok((cell, reader.delays(instances)?))
        });
        let (cell, delays) = read.map_err(|fault| TechnologyError::Delays {
            path: path.to_owned(),
            cell: name.clone(),
            fault,
        })?;
        let dedicated = cell.ports.iter().filter(|port| port.has(DEDICATED));
        let timing = CellTiming {
            file: path.to_owned(),
            delays,
            lut_inputs: facts[name].lut_inputs.clone(),
            dedicated: dedicated.map(|port| port.name.clone()).collect(),
            net_delays,
            cover_delay: facts[name].cover_delay,
        };
        Ok((name.clone(), timing))
    });
    timings.collect()
}

struct Reader<'c> {
    cell: &'c ModuleHeader,
    timescale: Timescale,
}

impl Reader<'_> {
    fn delays<'e>(
        &self,
        instances: impl IntoIterator<Item = (&'e String, &'e Vec<Entry>)>,
    ) -> Result<Vec<CellDelay>, DelayFault> {
        let mut delays = Vec::new();
        for (instance, entries) in instances {
            if instance != "*" {
                return Err(DelayFault::Instance(instance.clone()));
            }
            for entry in entries {
                delays.push(self.delay(entry)?);
            }
        }
        delays.sort_by(|one, other| one.span.cmp(&other.span));
        Ok(delays)
    }

    fn delay(&self, entry: &Entry) -> Result<CellDelay, DelayFault> {
        let name = || entry.key().to_string();
        match entry {
            Entry::Iopath(Iopath {
                mode: DelayMode::Absolute,
                delay,
                cond,
                input,
                output,
                retain,
            }) if retain.is_empty() => {
                let condition = match cond {
                    None => None,
                    Some(DelayCond::Cond(condition)) => Some(condition),
                    Some(DelayCond::Else) => return Err(DelayFault::Unsupported(name())),
                };
                let conditions = self.conditions(condition)?;
                let from = self.pin(&input.port)?;
                let output = self.pin(&output.port)?;
                let delay = match delay.delvals() {
                    [Delval {
                        value,
                        limits: None,
                    }] => self.picoseconds(value),
                    _ => None,
                };
                let delay = delay.ok_or_else(|| DelayFault::NoSingleDelay(name()))?;
                let span = match input.edge {
                    Some(_) => Span::ClockTo { output },
                    None => Span::Path {
                        input: from,
                        output,
                    },
                };
                Ok(CellDelay {
                    conditions,
                    span,
                    delay,
                })
            }
            Entry::LimitCheck(LimitCheck {
                kind: LimitCheckKind::Setup,
                data,
                reference,
                limit,
            }) => {
                let conditions = [&data.cond, &reference.cond].into_iter().flatten();
                let conditions = self.conditions(conditions)?;
                self.pin(&reference.port)?;
                let input = match self.pin(&data.port)? {
                    Pin { port, bit: None } => port,
                    Pin { bit: Some(_), .. } => {
                        return Err(DelayFault::SetupOfBit(data.port.clone()))
                    }
                };
                let delay = self.picoseconds(limit);
                let delay = delay.ok_or_else(|| DelayFault::NoSingleDelay(name()))?;
                Ok(CellDelay {
                    conditions,
                    span: Span::Setup { input },
                    delay,
                })
            }
            _ => Err(DelayFault::Unsupported(name())),
        }
    }

    fn pin(&self, text: &str) -> Result<Pin, DelayFault> {
        let pin = Pin::read(text).ok_or_else(|| DelayFault::NotAPin(text.to_owned()))?;
        match self.cell.port(&pin.port) {
            Some(_) => Ok(pin),
            None => Err(DelayFault::UnknownPort(pin.port)),
        }
    }

    fn conditions<'e>(
        &self,
        conditions: impl IntoIterator<Item = &'e Cond>,
    ) -> Result<Vec<Condition>, DelayFault> {
        let conditions = conditions.into_iter();
        let conditions = conditions.map(|condition| self.condition(&condition.equation));
        conditions.collect()
    }

    fn condition(&self, text: &str) -> Result<Condition, DelayFault> {
        let condition =
            Condition::read(text).ok_or_else(|| DelayFault::Condition(text.to_owned()))?;
        for Comparison { parameter, value } in condition.comparisons() {
            if !self.cell.parameters.contains(parameter) {
                return Err(DelayFault::UnknownParameter {
                    parameter: parameter.clone(),
                    condition: text.to_owned(),
                });
            }
            match value {
                Value::Word(word) if self.cell.parameters.contains(word) => {
                    return Err(DelayFault::ComparedParameters {
                        parameter: word.clone(),
                        condition: text.to_owned(),
                    })
                }
                Value::Word(_) | Value::Integer(_) => {}
            }
        }
        Ok(condition)
    }

    /// The delay in ps, or `None` if the corners differ or it is not a whole number.
    fn picoseconds(&self, values: &Values) -> Option<Picoseconds> {
        let [Some(least), Some(typical), Some(most)] = values.corners() else {
            return None;
        };
        if least != typical || typical != most {
            return None;
        }
        let femtoseconds = most.mul(&Number::from(self.timescale.femtoseconds()));
        let femtoseconds: u64 = format_whole(&femtoseconds).parse().ok()?;
        let is_whole = femtoseconds.is_multiple_of(FEMTOSECONDS_IN_A_PICOSECOND);
        is_whole.then_some(Picoseconds(femtoseconds / FEMTOSECONDS_IN_A_PICOSECOND))
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::technology::attributes::Role;
    use crate::technology::NetKind;

    const CELL: &str =
        "(* blackbox, cover_delay = 3 *) module ADD (output [1:0] O, input [1:0] A, (* dedicated *) input C, (* lut_inputs = 2 *) input S); endmodule";

    /// A net takes 10 ps, or 20 ps in the cover of the logic, where each path takes 3 ps.
    fn delays(timescale: &str, entries: &str) -> CellTiming {
        let directory = tempfile::tempdir().unwrap();
        let [cells, file] = ["cells.v", "timing.sdf"].map(|name| directory.path().join(name));
        let header = format!("(DELAYFILE (TIMESCALE {timescale})");
        let text = format!("{header} (CELL (CELLTYPE \"ADD\") (INSTANCE *) {entries}))");
        std::fs::write(&cells, CELL).unwrap();
        std::fs::write(&file, text).unwrap();
        let cells = MapFile::read(cells, BTreeMap::new(), Role::BlackBoxes).unwrap();
        let facts = BlackBox::all(&cells).unwrap();
        let net_delays = NetDelays {
            general: Picoseconds(10),
            in_cover: Picoseconds(20),
        };
        read(&file, net_delays, &cells, &facts)
            .unwrap()
            .remove("ADD")
            .unwrap()
    }

    #[rstest]
    #[case::all_bits("1ps", "(IOPATH A O (5))", ("A", None), ("O", None), [15, 23])]
    #[case::one_bit("1ps", "(IOPATH A[1] O[0] (5))", ("A", Some(1)), ("O", Some(0)), [15, 23])]
    #[case::dedicated_net("1ps", "(IOPATH C O (5))", ("C", None), ("O", None), [5, 3])]
    #[case::lut_in_front("1ps", "(IOPATH S O (5))", ("S", None), ("O", None), [15, 3])]
    #[case::nanoseconds("1ns", "(IOPATH A O (0.427))", ("A", None), ("O", None), [437, 23])]
    fn a_path_starts_with_its_net(
        #[case] timescale: &str,
        #[case] entry: &str,
        #[case] input: (&str, Option<u32>),
        #[case] output: (&str, Option<u32>),
        #[case] expected: [u64; 2],
    ) {
        let timing = delays(timescale, &format!("(DELAY (ABSOLUTE {entry}))"));
        let [input, output] = [input, output].map(|(port, bit)| Pin {
            port: port.into(),
            bit,
        });
        let nets = [NetKind::Operator, NetKind::Cover];
        for (nets, expected) in nets.into_iter().zip(expected) {
            let delays = timing.with(&[], nets).unwrap();
            let paths: Vec<_> = delays.paths_to("O").collect();
            assert_eq!(paths, [(&input, &output, Picoseconds(expected))]);
        }
    }

    #[test]
    fn a_clock_edge_and_a_setup_have_no_net() {
        let timing = delays(
            "1ps",
            "(DELAY (ABSOLUTE (IOPATH (posedge C) O (5))))
             (TIMINGCHECK (SETUP A (posedge C) (7)) (SETUP A (negedge C) (6)))",
        );
        let delays = timing.with(&[], NetKind::Cover).unwrap();
        let clock_to: Vec<_> = delays.clock_to("O").map(|(_, delay)| delay).collect();
        assert_eq!(
            (clock_to, delays.setup("A")),
            (vec![Picoseconds(5)], Picoseconds(7))
        );
        assert_eq!(delays.paths_to("O").count(), 0);
    }

    #[test]
    fn the_order_of_the_entries_does_not_matter() {
        let entries = [
            "(IOPATH C O[1] (3))",
            "(IOPATH A[1] O (2))",
            "(IOPATH A[0] O (1))",
        ];
        let mut reversed = entries;
        reversed.reverse();
        let [first, second] = [entries, reversed].map(|entries| {
            let entries = entries.concat();
            let timing = delays("1ps", &format!("(DELAY (ABSOLUTE {entries}))"));
            let delays = timing.with(&[], NetKind::Operator).unwrap();
            let paths = delays.paths_to("O");
            let paths = paths.map(|(input, output, delay)| (input.clone(), output.clone(), delay));
            paths.collect::<Vec<_>>()
        });
        assert_eq!(first, second);
    }
}
