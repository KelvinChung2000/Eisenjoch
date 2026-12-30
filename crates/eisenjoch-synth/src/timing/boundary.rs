use std::collections::HashMap;

use super::arrival::ProductDelays;
use super::graph::{multiplications, Function, Graph};
use super::slack::operand_delays;
use crate::accumulation::held_product;
use crate::cell::{Cell, Declarations};
use crate::ffi::Api;
use crate::logic::End;
use crate::operation::{Operation, Value};
use crate::pass::PassFailure;
use crate::target::{Delay, Dsp, Picoseconds, TargetCosts};
use crate::technology::{CellDelays, NetKind, Pin, Technology};
use crate::view::HwModule;

/// The timing of the ops that LUTs do not cover. A multiplication uses DSPs if it
/// can.
pub(crate) struct Boundaries<'c, 'm> {
    graph: Graph<'c, 'm>,
    cells: TimedCells<'c, 'm>,
}

/// The cells of a design with the delays that the manifest gives them.
#[derive(Clone, Copy)]
pub(crate) struct TimedCells<'c, 'm> {
    pub(crate) technology: &'c Technology,
    pub(crate) declarations: &'c Declarations<'m>,
    pub(crate) nets: NetKind,
}

/// When the last bit of an output of a cell settles.
#[derive(Clone, Debug, Default)]
pub(crate) struct CellOutput<'m> {
    pub(super) start: Picoseconds,
    /// The slowest path from each operand.
    pub(super) paths: HashMap<Value<'m>, Picoseconds>,
}

pub(crate) type CellOutputs<'m> = HashMap<Value<'m>, CellOutput<'m>>;

/// When one bit of an output of a cell settles.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct CellBit<'m> {
    pub(crate) start: Picoseconds,
    pub(crate) paths: Vec<CellPath<'m>>,
}

/// A path from one bit of an operand through a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CellPath<'m> {
    pub(crate) source: Value<'m>,
    pub(crate) index: u32,
    pub(crate) delay: Picoseconds,
    /// The most inputs of a LUT in front of the pin, if it takes one.
    pub(crate) lut_inputs: Option<usize>,
}

/// How a cell reads the bits of an operand.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Port {
    pub(crate) end: End,
    pub(crate) lut_inputs: Option<usize>,
}

/// When the result of an op settles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Settling<'m> {
    AfterClock(Picoseconds),
    AfterOperands(Delay),
    /// Each bit has its own paths.
    ByBit(Vec<CellBit<'m>>),
}

impl<'m> CellOutput<'m> {
    fn of_word(bits: &[CellBit<'m>]) -> Self {
        let mut output = Self::default();
        for bit in bits {
            output.start = output.start.max(bit.start);
            for path in &bit.paths {
                let delay = output.paths.entry(path.source).or_default();
                *delay = path.delay.max(*delay);
            }
        }
        output
    }
}

impl<'c, 'm> TimedCells<'c, 'm> {
    pub(crate) fn outputs(self, module: HwModule<'m>) -> Result<CellOutputs<'m>, PassFailure> {
        let mut outputs = CellOutputs::new();
        for instance in module.operation().body() {
            let Some((cell, timing)) = self.cell(instance)? else {
                continue;
            };
            for (value, (port, width)) in instance.results().into_iter().zip(&cell.outputs) {
                let bits = cell_bits(instance.api, &cell, &timing, port, *width)?;
                outputs.insert(value, CellOutput::of_word(&bits));
            }
        }
        Ok(outputs)
    }

    fn cell(
        self,
        instance: Operation<'m>,
    ) -> Result<Option<(Cell<'m>, CellDelays<'c>)>, PassFailure> {
        let Some(cell) = self.declarations.cell(instance) else {
            return Ok(None);
        };
        let Some(timing) = self.technology.timing(&cell.module) else {
            return Ok(None);
        };
        let delays = timing
            .with(&cell.parameters, self.nets)
            .map_err(|parameter| PassFailure::TimingWithoutParameter {
                cell: cell.module.clone(),
                parameter: parameter.to_owned(),
            })?;
        Ok(Some((cell, delays)))
    }
}

impl<'c, 'm> Boundaries<'c, 'm> {
    pub(crate) fn of(
        costs: &'c dyn TargetCosts,
        cells: TimedCells<'c, 'm>,
        module: HwModule<'m>,
    ) -> Self {
        let products = multiplications(module).map(|operation| operand_delays(costs, operation));
        Self {
            graph: Graph::without_nodes(costs, module, CellOutputs::new(), products),
            cells,
        }
    }

    /// The port behind each operand of `reader`.
    pub(crate) fn ports(&self, reader: Operation<'m>) -> Result<Vec<Port>, PassFailure> {
        let mut ports = vec![Port::default(); reader.operands().len()];
        if let Some((cell, timing)) = self.cells.cell(reader)? {
            for (port, (name, _)) in ports.iter_mut().zip(&cell.inputs) {
                port.end.setup = timing.setup(name);
                port.lut_inputs = timing.lut_inputs(name);
            }
        }
        if let Some(data) = ports.first_mut() {
            data.end.absorbed = self.absorbed(reader);
        }
        Ok(ports)
    }

    /// What a DSP saves on the path to the data of a register that it takes in.
    fn absorbed(&self, reader: Operation<'m>) -> Picoseconds {
        let product = held_product(reader).map(|product| self.graph.product(product));
        let dsp = product.and_then(|product| self.graph.only_dsp(product));
        dsp.map_or(Picoseconds(0), |Dsp { delays, .. }| {
            delays.multiply.saturating_sub(delays.multiply_to_register)
        })
    }

    pub(crate) fn settling(&self, value: Value<'m>) -> Result<Settling<'m>, PassFailure> {
        let source = value.defining_operation(self.graph.api);
        let cell = source
            .map(|source| self.cells.cell(source))
            .transpose()?
            .flatten();
        Ok(match source.zip(cell) {
            Some((source, (cell, timing))) => {
                let mut outputs = source.results().into_iter().zip(&cell.outputs);
                let output = outputs.find(|(result, _)| *result == value);
                let (_, (port, width)) = output.expect("the op has the result");
                Settling::ByBit(cell_bits(self.graph.api, &cell, &timing, port, *width)?)
            }
            None => self.settling_as_a_word(value),
        })
    }

    fn settling_as_a_word(&self, value: Value<'m>) -> Settling<'m> {
        let delays = &self.graph.delays;
        let (function, _) = self.graph.function(value);
        match function {
            Function::Start(time) => Settling::AfterClock(time),
            Function::ProductRegister(product) => {
                Settling::AfterClock(match self.graph.only_dsp(product) {
                    Some(dsp) => dsp.delays.registered_product,
                    None => delays.register,
                })
            }
            Function::Block(delay) => Settling::AfterOperands(Delay::of_all_bits(delay)),
            Function::Product(product) => {
                let ProductDelays { in_luts, in_dsps } = self.graph.products[product.0];
                Settling::AfterOperands(match in_dsps {
                    Some(in_dsps) => in_dsps.delay,
                    None => in_luts,
                })
            }
            Function::Sum { adder, .. } => Settling::AfterOperands(adder),
            Function::Cell { .. } => unreachable!("the graph has no outputs of cells"),
            Function::Wires | Function::Extract(_) | Function::Gates | Function::End { .. } => {
                Settling::AfterOperands(Delay::default())
            }
        }
    }
}

fn cell_bits<'m>(
    api: &'static Api,
    cell: &Cell<'m>,
    timing: &CellDelays<'_>,
    output: &str,
    width: u32,
) -> Result<Vec<CellBit<'m>>, PassFailure> {
    let bits_of = |pin: &Pin, width: u32| {
        pin.bits(width)
            .ok_or_else(|| PassFailure::TimingWithoutBit {
                cell: cell.module.clone(),
                port: pin.port.clone(),
                file: timing.file().clone(),
            })
    };
    let mut bits = vec![CellBit::default(); width as usize];
    for (pin, delay) in timing.clock_to(output) {
        for index in bits_of(pin, width)? {
            let start = &mut bits[index as usize].start;
            *start = (*start).max(delay);
        }
    }
    for (input, pin, delay) in timing.paths_to(output) {
        let mut inputs = cell.inputs.iter();
        let Some((_, source)) = inputs.find(|(port, _)| *port == input.port) else {
            continue;
        };
        let sources = bits_of(input, source.width(api))?;
        for index in bits_of(pin, width)? {
            let paths = sources.clone().map(|index| CellPath {
                source: *source,
                index,
                delay,
                lut_inputs: timing.lut_inputs(&input.port),
            });
            bits[index as usize].paths.extend(paths);
        }
    }
    Ok(bits)
}
