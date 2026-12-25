use super::arrival::ProductDelays;
use super::graph::{multiplications, Function, Graph};
use super::slack::operand_delays;
use crate::accumulation::held_product;
use crate::operation::{Operation, Value};
use crate::target::{Delay, Picoseconds, TargetCosts};
use crate::view::HwModule;

/// The timing of the ops that LUTs do not cover. A multiplication uses DSPs if it
/// can.
pub(crate) struct Boundaries<'c, 'm> {
    graph: Graph<'c, 'm>,
}

/// When the result of an op settles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Settling {
    AfterClock(Picoseconds),
    AfterOperands(Delay),
}

impl<'c, 'm> Boundaries<'c, 'm> {
    pub(crate) fn of(costs: &'c dyn TargetCosts, module: HwModule<'m>) -> Self {
        let products = multiplications(module).map(|operation| operand_delays(costs, operation));
        Self {
            graph: Graph::without_nodes(costs, module, products),
        }
    }

    /// What a DSP saves on the path into `operand` if it takes in the register that
    /// reads it.
    pub(crate) fn absorbed(&self, reader: Operation<'m>, operand: usize) -> Picoseconds {
        let product = held_product(reader).filter(|_| operand == 0);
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

    pub(crate) fn settling(&self, value: Value<'m>) -> Settling {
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
