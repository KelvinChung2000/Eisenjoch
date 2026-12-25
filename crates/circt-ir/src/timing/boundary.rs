use super::arrival::ProductDelays;
use super::graph::{multiplications, Function, Graph};
use super::slack::operand_delays;
use crate::accumulation::held_product;
use crate::cell::{Cell, Declarations};
use crate::ffi::Api;
use crate::logic::End;
use crate::operation::{Operation, Value};
use crate::pass::PassFailure;
use crate::target::{Delay, Picoseconds, TargetCosts};
use crate::technology::{CellDelays, Delays, Technology};
use crate::view::HwModule;

/// The timing of the ops that LUTs do not cover. A multiplication uses DSPs if it
/// can.
pub(crate) struct Boundaries<'c, 'm> {
    graph: Graph<'c, 'm>,
    technology: &'c Technology,
    declarations: &'c Declarations<'m>,
}

/// When one bit of an output of a cell settles.
#[derive(Clone, Debug, PartialEq, Eq)]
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
}

/// When the result of an op settles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Settling<'m> {
    AfterClock(Picoseconds),
    AfterOperands(Delay),
    /// Each bit has its own paths.
    ByBit(Vec<CellBit<'m>>),
}

impl<'c, 'm> Boundaries<'c, 'm> {
    pub(crate) fn of(
        costs: &'c dyn TargetCosts,
        technology: &'c Technology,
        declarations: &'c Declarations<'m>,
        module: HwModule<'m>,
    ) -> Self {
        let products = multiplications(module).map(|operation| operand_delays(costs, operation));
        Self {
            graph: Graph::without_nodes(costs, module, products),
            technology,
            declarations,
        }
    }

    fn cell(
        &self,
        instance: Operation<'m>,
    ) -> Result<Option<(Cell<'m>, CellDelays<'c>)>, PassFailure> {
        let Some(cell) = self.declarations.cell(instance) else {
            return Ok(None);
        };
        let Some(timing) = self.technology.timing(&cell.module) else {
            return Ok(None);
        };
        let delays = timing.with(&cell.parameters).map_err(|parameter| {
            PassFailure::TimingWithoutParameter {
                cell: cell.module.clone(),
                parameter: parameter.to_owned(),
            }
        })?;
        Ok(Some((cell, delays)))
    }

    /// The end of the paths into each operand of `reader`.
    pub(crate) fn ends(&self, reader: Operation<'m>) -> Result<Vec<End>, PassFailure> {
        let mut ends = vec![End::default(); reader.operands().len()];
        if let Some((cell, timing)) = self.cell(reader)? {
            for (end, (port, _)) in ends.iter_mut().zip(&cell.inputs) {
                end.setup = timing.setup(port);
            }
        }
        if let Some(data) = ends.first_mut() {
            data.absorbed = self.absorbed(reader);
        }
        Ok(ends)
    }

    /// What a DSP saves on the path to the data of a register that it takes in.
    fn absorbed(&self, reader: Operation<'m>) -> Picoseconds {
        let product = held_product(reader);
        let absorbs = product.is_some_and(|product| {
            let product = self.graph.product(product);
            self.graph.products[product.0].dsps == 1
        });
        let delays = &self.graph.delays;
        match absorbs {
            true => delays.multiply.saturating_sub(delays.multiply_to_register),
            false => Picoseconds(0),
        }
    }

    pub(crate) fn settling(&self, value: Value<'m>) -> Result<Settling<'m>, PassFailure> {
        let source = value.defining_operation(self.graph.api);
        let cell = source
            .map(|source| self.cell(source))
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
                Settling::AfterClock(match self.graph.products[product.0].dsps {
                    1 => delays.registered_product,
                    _ => delays.register,
                })
            }
            Function::Block(delay) => Settling::AfterOperands(Delay::of_all_bits(delay)),
            Function::Product(product) => {
                let ProductDelays { in_luts, dsps } = self.graph.products[product.0];
                Settling::AfterOperands(match dsps.checked_sub(1) {
                    Some(following) => {
                        Delay::of_all_bits(delays.multiply + delays.cascade * following)
                    }
                    None => in_luts,
                })
            }
            Function::Sum { adder, .. } => Settling::AfterOperands(adder),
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
    let start = timing.clock_to(output);
    let paths = Vec::new();
    let mut bits = vec![CellBit { start, paths }; width as usize];
    let misfit = |port: &str| PassFailure::TimingWithoutBit {
        cell: cell.module.clone(),
        port: port.to_owned(),
        reference: timing.source.to_owned(),
    };
    for (pin, delays) in timing.paths_to(output) {
        let mut inputs = cell.inputs.iter();
        let Some((_, source)) = inputs.find(|(port, _)| *port == pin.port) else {
            continue;
        };
        let input_width = source.width(api);
        let indices = match pin.bit {
            Some(index) => index..index + 1,
            None => 0..input_width,
        };
        if indices.end > input_width {
            return Err(misfit(&pin.port));
        }
        let delays = match delays {
            Delays::Same(delay) => &vec![*delay; bits.len()],
            Delays::ByBit(delays) => delays,
        };
        let first = bits.len().checked_sub(delays.len());
        let first = first.ok_or_else(|| misfit(output))?;
        for (bit, delay) in bits[first..].iter_mut().zip(delays) {
            bit.paths.extend(indices.clone().map(|index| CellPath {
                source: *source,
                index,
                delay: *delay,
            }));
        }
    }
    Ok(bits)
}
