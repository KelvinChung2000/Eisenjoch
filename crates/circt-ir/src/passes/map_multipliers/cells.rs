use std::collections::BTreeSet;

use num_bigint::BigUint;

use super::super::nets::Nets;
use super::block::{Addend, Block, Route, Source};
use crate::cell::{Cell, Declarations, Setting};
use crate::operation::Value;
use crate::register_type::Polarity;
use crate::rewrite::Rewriter;
use crate::technology::multiplier::{Controls, MultiplierBlock, Signs, Stage, Summand};
use crate::view::Constant;
use crate::wiring::Bit;

const STAGES: [(Stage, &str); 7] = [
    (Stage::A, "A_REGS"),
    (Stage::B, "B_REGS"),
    (Stage::C, "C_REGS"),
    (Stage::D, "D_REGS"),
    (Stage::PreSum, "PRE_SUM_REGS"),
    (Stage::Product, "PRODUCT_REGS"),
    (Stage::Output, "OUTPUT_REGS"),
];

/// Makes a generic cell for each block.
pub(super) struct CellBuilder<'a, 'm> {
    library: &'a MultiplierBlock,
    blocks: &'a [Block<'m>],
    /// The output and the cascade of each block.
    made: Vec<Option<Outputs<'m>>>,
}

#[derive(Clone, Copy)]
struct Outputs<'m> {
    output: Value<'m>,
    cascade: Option<Value<'m>>,
}

fn integer(value: u32) -> Setting {
    Setting::Integer(Constant::new(32, &BigUint::from(value)))
}

fn text(value: &str) -> Setting {
    Setting::Text(value.to_owned())
}

impl<'a, 'm> CellBuilder<'a, 'm> {
    pub(super) fn new(library: &'a MultiplierBlock, blocks: &'a [Block<'m>]) -> Self {
        Self {
            library,
            blocks,
            made: vec![None; blocks.len()],
        }
    }

    pub(super) fn build(
        &mut self,
        rewriter: &mut Rewriter<'m>,
        nets: &mut Nets<'m>,
        declarations: &mut Declarations<'m>,
    ) {
        for index in 0..self.blocks.len() {
            let mut open = vec![index];
            while let Some(index) = open.pop() {
                match self.blocks[index].addend {
                    _ if self.made[index].is_some() => {}
                    Addend::Block { block, .. } if self.made[block].is_none() => {
                        open.extend([index, block]);
                    }
                    _ => {
                        let made = self.instance(rewriter, nets, declarations, index);
                        self.made[index] = Some(made);
                    }
                }
            }
        }
    }

    /// The new bit for a source.
    pub(super) fn bit(&self, source: Source<'m>) -> Bit<'m> {
        match source {
            Source::Bit(bit) => bit,
            Source::Block { block, bit } => Bit::Signal {
                value: self.outputs(block).output,
                index: bit,
            },
        }
    }

    fn outputs(&self, block: usize) -> Outputs<'m> {
        self.made[block].expect("a block is made after those that it reads")
    }

    fn instance(
        &self,
        rewriter: &mut Rewriter<'m>,
        nets: &mut Nets<'m>,
        declarations: &mut Declarations<'m>,
        index: usize,
    ) -> Outputs<'m> {
        let library = self.library;
        let block = &self.blocks[index];
        rewriter.insert_before(block.origin, block.origin);
        let width = library.output_width();
        let mut cell = Cell {
            module: library.cell.clone(),
            inputs: Vec::new(),
            outputs: vec![("Y".to_owned(), width)],
            parameters: self.parameters(block),
        };
        let clock = match block.packed.clock {
            Some(clock) => nets.literal(rewriter, clock.literal),
            None => nets.bit(rewriter, Bit::Constant(false)),
        };
        let mut input = |name: &str, value| cell.inputs.push((name.to_owned(), value));
        input("CLK", clock);
        for (name, term, port) in [("A", &block.a, library.a), ("B", &block.b, library.b)] {
            input(name, nets.word(rewriter, &term.extended(port.width)));
        }
        if library.pre_adder.is_some() {
            let d = match &block.pre_sum {
                Some(pre_sum) => pre_sum.d.extended(library.a.width),
                None => vec![Bit::Constant(false); library.a.width as usize],
            };
            input("D", nets.word(rewriter, &d));
        }
        if library.post_adder.is_some() {
            let c = match &block.addend {
                Addend::Term(term) => term.extended(width),
                Addend::Block {
                    block,
                    shift,
                    route: Route::Fabric,
                } => (*shift..shift + width)
                    .map(|bit| self.bit(self.blocks[*block].source(*block, bit)))
                    .collect(),
                _ => vec![Bit::Constant(false); width as usize],
            };
            input("C", nets.word(rewriter, &c));
        }
        if library.cascade.is_some() {
            let cascade = match block.addend {
                Addend::Block {
                    block,
                    route: Route::Cascade,
                    ..
                } => self.outputs(block).cascade,
                _ => None,
            };
            let cascade = cascade.unwrap_or_else(|| rewriter.constant(width, &BigUint::from(0_u8)));
            input("CASCADE_IN", cascade);
            cell.outputs.push(("CASCADE_OUT".to_owned(), width));
        }
        for pin in self.pins(|controls| controls.enable.as_ref()) {
            let net = match block.packed.enables.get(pin) {
                Some(enable) => nets.condition(rewriter, &vec![enable.clone()], Polarity::Positive),
                None => nets.bit(rewriter, Bit::Constant(true)),
            };
            cell.inputs.push((format!("EN_{pin}"), net));
        }
        for pin in self.pins(|controls| controls.reset.as_ref()) {
            let net = match block.packed.resets.get(pin) {
                Some(Some(reset)) => nets.condition(rewriter, reset, Polarity::Positive),
                _ => nets.bit(rewriter, Bit::Constant(false)),
            };
            cell.inputs.push((format!("RST_{pin}"), net));
        }
        let outputs = rewriter.instance(declarations, &block.name, &cell);
        Outputs {
            output: outputs[0],
            cascade: outputs.get(1).copied(),
        }
    }

    fn pins(&self, pin: impl Fn(&'a Controls) -> Option<&'a String>) -> BTreeSet<&'a String> {
        let stages = self.library.registers.stages.values();
        stages.flatten().filter_map(pin).collect()
    }

    fn parameters(&self, block: &Block<'m>) -> Vec<(String, Setting)> {
        let library = self.library;
        let mut parameters = Vec::new();
        let mut add = |name: &str, setting| parameters.push((name.to_owned(), setting));
        if library.signs != Signs::Signed {
            add("A_SIGNED", integer(block.signed[0].into()));
            add("B_SIGNED", integer(block.signed[1].into()));
        }
        for (stage, name) in STAGES {
            if !library.registers_at(stage).is_empty() {
                add(name, integer(block.packed.count(stage) as u32));
            }
        }
        if library.pre_adder.is_some() {
            let pre_adder = match &block.pre_sum {
                None => "NONE",
                Some(pre_sum) if pre_sum.subtracts => "SUBTRACT",
                Some(_) => "ADD",
            };
            add("PRE_ADDER", text(pre_adder));
        }
        if library.post_adder.is_some() {
            let (addend, cascade_shift) = match block.addend {
                Addend::None => ("NONE", 0),
                Addend::Output => ("OUTPUT", 0),
                Addend::Block {
                    shift,
                    route: Route::Cascade,
                    ..
                } => ("CASCADE", shift),
                Addend::Term(_) | Addend::Block { .. } => ("C", 0),
            };
            add("ADDEND", text(addend));
            if library.cascade.is_some() {
                add("CASCADE_SHIFT", integer(cascade_shift));
            }
            let negated = match block.negated {
                None => "NONE",
                Some(Summand::Product) => "PRODUCT",
                Some(Summand::Addend) => "ADDEND",
            };
            add("NEGATE", text(negated));
        }
        parameters
    }
}
