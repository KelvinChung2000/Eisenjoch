use std::collections::HashMap;
use std::fmt;

use super::nets::{Net, Nets};
use crate::cell::{Cell, Setting};
use crate::operation::{Operation, Value};
use crate::passes::techmap::elaboration::literal;
use crate::technology::constructions::Constructions;
use crate::technology::ModuleHeader;
use crate::wiring::Bit;

/// An operator with its inputs. Equal operators have equal outputs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Operator {
    pub(super) name: String,
    pub(super) parameters: Vec<(String, Setting)>,
    pub(super) inputs: Vec<(String, Vec<Net>)>,
}

/// Everything that the choice of a map file can depend on. The nets have the numbers from 1
/// on in the order of their first use.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub(super) operator: Operator,
    /// The names and the widths of the outputs that something reads.
    pub(super) outputs: Vec<(String, u32)>,
}

/// A key at one place in a module, with a bit for each of its nets.
pub(super) struct Site<'m> {
    pub(super) key: Key,
    pub(super) bits: Vec<Bit<'m>>,
}

impl Operator {
    pub(super) fn new(
        constructions: &Constructions,
        name: &str,
        parameters: Vec<(String, Setting)>,
        inputs: Vec<(String, Vec<Net>)>,
    ) -> Self {
        let mut operator = Self {
            name: name.to_owned(),
            parameters,
            inputs,
        };
        operator.sort(constructions);
        operator
    }

    /// Puts the nets at each place of the symmetric inputs in order. The constants are first
    /// and the complements last.
    fn sort(&mut self, constructions: &Constructions) {
        let symmetric: Vec<_> = constructions.symmetric_ports(&self.name).collect();
        let inputs = self.inputs.iter_mut();
        let inputs = inputs.filter(|(name, _)| symmetric.contains(&name.as_str()));
        let mut inputs: Vec<_> = inputs.map(|(_, nets)| nets).collect();
        let places = inputs.first().map_or(0, |nets| nets.len());
        for place in 0..places {
            let mut nets: Vec<_> = inputs.iter().map(|nets| nets[place]).collect();
            nets.sort_by_key(|net| (!net.is_constant(), net.is_inverted(), *net));
            for (input, net) in inputs.iter_mut().zip(nets) {
                input[place] = net;
            }
        }
    }
}

impl Key {
    /// Whether a module of a map file has all ports that the operator needs.
    pub(super) fn fits(&self, module: &ModuleHeader) -> bool {
        let inputs = self.operator.inputs.iter().map(|(name, _)| name);
        let outputs = self.outputs.iter().map(|(name, _)| name);
        let mut ports = inputs.chain(outputs);
        module.name == self.operator.name && ports.all(|port| module.port(port).is_some())
    }

    /// The number of nets, without the constant one.
    pub(super) fn nets(&self) -> usize {
        let nets = self.operator.inputs.iter().flat_map(|(_, nets)| nets);
        nets.map(|net| net.number()).max().unwrap_or(0)
    }
}

impl<'m> Site<'m> {
    pub(super) fn new(
        nets: &Nets<'m>,
        mut operator: Operator,
        outputs: Vec<(String, u32)>,
    ) -> Self {
        let mut numbers = HashMap::new();
        let mut bits = Vec::new();
        let inputs = operator.inputs.iter_mut();
        for net in inputs.flat_map(|(_, inputs)| inputs) {
            if !net.is_constant() {
                let number = *numbers.entry(net.number()).or_insert_with(|| {
                    bits.push(nets.bit(net.number()));
                    bits.len()
                });
                *net = Net::numbered(number).inverted_if(net.is_inverted());
            }
        }
        let key = Key { operator, outputs };
        Self { key, bits }
    }

    /// An operator that a map file instantiates.
    pub(super) fn of_cell(
        nets: &mut Nets<'m>,
        constructions: &Constructions,
        operation: Operation<'m>,
        cell: &Cell<'m>,
    ) -> Self {
        let inputs = cell.inputs.iter();
        let inputs = inputs.map(|(name, value)| (name.clone(), nets.all(*value)));
        let inputs = inputs.collect();
        let parameters = cell.parameters.clone();
        let operator = Operator::new(constructions, &cell.module, parameters, inputs);
        let outputs = cell.outputs.iter().zip(operation.results());
        let outputs = outputs.filter(|(_, result)| is_read(operation, *result));
        let outputs = outputs.map(|(output, _)| output.clone());
        Self::new(nets, operator, outputs.collect())
    }
}

fn is_read<'m>(operation: Operation<'m>, result: Value<'m>) -> bool {
    result.users(operation.api).next().is_some()
}

impl fmt::Display for Key {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { operator, outputs } = self;
        let parameters = operator.parameters.iter();
        let parameters = parameters.map(|(name, setting)| format!("{name} = {}", literal(setting)));
        let outputs = outputs.iter().map(|(name, _)| name.as_str());
        write!(
            formatter,
            "`{}` with {} and the outputs {}",
            operator.name,
            parameters.collect::<Vec<_>>().join(", "),
            outputs.collect::<Vec<_>>().join(", ")
        )
    }
}
