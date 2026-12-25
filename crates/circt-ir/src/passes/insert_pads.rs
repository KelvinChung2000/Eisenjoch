use std::collections::HashSet;
use std::sync::Arc;

use crate::cell::{Cell, Declarations};
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::technology::{Buffer, Technology};
use crate::view::{Design, Direction, HwModule};
use crate::wiring::Bit;

/// Marks the pin of a pad cell that connects to the outside.
const EXTERNAL_PIN: &str = "iopad_external_pin";

/// Puts the pad cells of the technology between the ports of the top module and the
/// logic, one for each bit, as `iopadmap -bits` of Yosys does. An input bit that
/// nothing reads gets none, and neither does a bit that has a pad. A technology can
/// have no pads.
#[derive(Clone)]
pub(super) struct InsertPads {
    technology: Arc<Technology>,
}

impl Pass for InsertPads {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "insert-pads";
    const SUMMARY: &'static str = "Connect the ports of the top module through pad cells";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let Some(pads) = &self.technology.pads else {
            return Ok(());
        };
        let top = design.top()?;
        let mut declarations = Declarations::of(&design);
        let padded = self.padded_bits(top, &declarations);
        let read = read_bits(top);
        let terminator = top.operation().block_terminator();
        rewrite_module(top, |rewriter| {
            rewriter.insert_before(terminator, top.operation());
            for port in top.ports() {
                if port.direction == Direction::Input {
                    let uses = uses_of(top, port.value);
                    let needs_pad = |bit| read.contains(&bit) && !padded.contains(&bit);
                    let padded = PaddedPort {
                        name: port.name,
                        value: port.value,
                        pad: &pads.input,
                    };
                    let inside = padded.insert(rewriter, &mut declarations, needs_pad);
                    for (operation, index) in uses {
                        operation.set_operand(index, inside);
                    }
                }
            }
            let outputs = top.ports().into_iter();
            let outputs = outputs.filter(|port| port.direction == Direction::Output);
            for (index, port) in outputs.enumerate() {
                let port = PaddedPort {
                    name: port.name,
                    value: port.value,
                    pad: &pads.output,
                };
                let outside =
                    port.insert(rewriter, &mut declarations, |bit| !padded.contains(&bit));
                terminator.set_operand(index, outside);
            }
        });
        Ok(())
    }
}

impl InsertPads {
    /// The bits at the external pins of the pad cells that the module holds.
    fn padded_bits<'m>(
        &self,
        top: HwModule<'m>,
        declarations: &Declarations<'m>,
    ) -> HashSet<Bit<'m>> {
        let mut padded = HashSet::new();
        for operation in top.operation().body() {
            let Some(cell) = declarations.cell(operation) else {
                continue;
            };
            let inputs = cell.inputs.iter().map(|(name, value)| (name, *value));
            let outputs = cell.outputs.iter().map(|(name, _)| name);
            for (name, value) in inputs.chain(outputs.zip(operation.results())) {
                if self.technology.marks(&cell.module, name, EXTERNAL_PIN) {
                    padded.extend(Bit::all(operation.api, value));
                }
            }
        }
        padded
    }
}

fn read_bits(module: HwModule<'_>) -> HashSet<Bit<'_>> {
    let operations = module.operation().body();
    let readers = operations.filter(|operation| !Bit::is_wiring(*operation));
    let operands = readers.flat_map(Operation::operands);
    operands
        .flat_map(|operand| Bit::all(module.operation().api, operand))
        .collect()
}

fn uses_of<'m>(module: HwModule<'m>, value: Value<'m>) -> Vec<(Operation<'m>, usize)> {
    let operations = module.operation().body();
    let uses = operations.flat_map(|operation| {
        let operands = operation.operands().into_iter().enumerate();
        operands.map(move |(index, operand)| (operation, index, operand))
    });
    uses.filter(|(_, _, operand)| *operand == value)
        .map(|(operation, index, _)| (operation, index))
        .collect()
}

struct PaddedPort<'p, 'm> {
    name: &'m str,
    value: Value<'m>,
    pad: &'p Buffer,
}

impl<'m> PaddedPort<'_, 'm> {
    /// The value on the other side of the pads.
    fn insert(
        &self,
        rewriter: &Rewriter<'m>,
        declarations: &mut Declarations<'m>,
        needs_pad: impl Fn(Bit<'m>) -> bool,
    ) -> Value<'m> {
        let is_word = Bit::all(rewriter.api(), self.value).nth(1).is_some();
        rewriter.replace_bits(self.value, |index, bit, net| {
            needs_pad(bit).then(|| {
                let name = match is_word {
                    true => format!("{}_pad[{index}]", self.name),
                    false => format!("{}_pad", self.name),
                };
                self.pad.insert(rewriter, declarations, &name, net)
            })
        })
    }
}

impl Buffer {
    /// Instantiates the buffer behind `net` and returns its output.
    pub(super) fn insert<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        declarations: &mut Declarations<'m>,
        name: &str,
        net: Value<'m>,
    ) -> Value<'m> {
        let cell = Cell {
            module: self.cell.clone(),
            inputs: vec![(self.input.clone(), net)],
            outputs: vec![(self.output.clone(), 1)],
            parameters: Vec::new(),
        };
        rewriter.instance(declarations, name, &cell)[0]
    }
}
