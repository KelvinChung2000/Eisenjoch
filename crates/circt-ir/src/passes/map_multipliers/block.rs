use std::collections::BTreeMap;

use super::super::map_memories::model::Clock;
use super::super::pins::{Clause, Condition};
use super::term::Term;
use crate::operation::Operation;
use crate::target::Extent;
use crate::technology::multiplier::{Registers, Stage, Summand};
use crate::wiring::Bit;

/// A multiplier block, with what it takes in around the product.
pub(super) struct Block<'m> {
    pub(super) name: String,
    /// The multiplication that it computes, or a part of it.
    pub(super) origin: Operation<'m>,
    /// The extent of its product.
    pub(super) product: Extent,
    /// The operand at the port `a`, which the pre-adder adds to `pre_sum` if there is one.
    pub(super) a: Term<'m>,
    pub(super) b: Term<'m>,
    /// Whether the block reads `a` and `b` as signed.
    pub(super) signed: [bool; 2],
    pub(super) pre_sum: Option<PreSum<'m>>,
    pub(super) addend: Addend<'m>,
    /// What the post-adder subtracts.
    pub(super) negated: Option<Summand>,
    /// The integers that the output shows.
    pub(super) output: Extent,
    /// The low bits of the output that matter to the design.
    pub(super) needed: u32,
    pub(super) packed: Packed<'m>,
}

impl<'m> Block<'m> {
    /// What shows bit `bit` of the output of this block, which is number `block`.
    pub(super) fn source(&self, block: usize, bit: u32) -> Source<'m> {
        let Extent { width, signed } = self.output;
        match bit < width {
            true => Source::Block { block, bit },
            false if signed => Source::Block {
                block,
                bit: width - 1,
            },
            false => Source::Bit(Bit::Constant(false)),
        }
    }

    /// The integer that enters the block in front of the registers at `stage`.
    pub(super) fn input(&self, stage: Stage) -> Option<&Term<'m>> {
        match (stage, &self.pre_sum, &self.addend) {
            (Stage::A, ..) => Some(&self.a),
            (Stage::B, ..) => Some(&self.b),
            (Stage::C, _, Addend::Term(term)) => Some(term),
            (Stage::D, Some(pre_sum), _) => Some(&pre_sum.d),
            _ => None,
        }
    }

    pub(super) fn input_mut(&mut self, stage: Stage) -> Option<&mut Term<'m>> {
        match (stage, &mut self.pre_sum, &mut self.addend) {
            (Stage::A, ..) => Some(&mut self.a),
            (Stage::B, ..) => Some(&mut self.b),
            (Stage::C, _, Addend::Term(term)) => Some(term),
            (Stage::D, Some(pre_sum), _) => Some(&mut pre_sum.d),
            _ => None,
        }
    }
}

/// Where a bit of a word comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Source<'m> {
    Bit(Bit<'m>),
    Block { block: usize, bit: u32 },
}

pub(super) struct PreSum<'m> {
    pub(super) d: Term<'m>,
    /// Whether the pre-adder subtracts `a`.
    pub(super) subtracts: bool,
}

pub(super) enum Addend<'m> {
    None,
    Term(Term<'m>),
    /// The output of another block without its lowest bits.
    Block {
        block: usize,
        shift: u32,
        route: Route,
    },
    /// The register at the output of the block itself.
    Output,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    /// The wires between neighbouring blocks.
    Cascade,
    /// The routing of the device, to the port `c`.
    Fabric,
}

/// What the registers of one word have in common.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Load<'m> {
    pub(super) clock: Clock<'m>,
    pub(super) enable: Vec<Clause<'m>>,
    pub(super) reset: Option<Condition<'m>>,
}

/// The registers that a block has taken in, and what drives their pins.
#[derive(Default)]
pub(super) struct Packed<'m> {
    pub(super) clock: Option<Clock<'m>>,
    pub(super) enables: BTreeMap<String, Vec<Clause<'m>>>,
    pub(super) resets: BTreeMap<String, Option<Condition<'m>>>,
    counts: BTreeMap<Stage, usize>,
}

impl<'m> Packed<'m> {
    pub(super) fn count(&self, stage: Stage) -> usize {
        self.counts.get(&stage).copied().unwrap_or(0)
    }

    /// Whether the block has one more register at `stage` with pins that are free or
    /// already do the same.
    pub(super) fn accepts(&self, registers: &Registers, stage: Stage, load: &Load<'m>) -> bool {
        let controls = registers.stages.get(&stage);
        let Some(controls) = controls.and_then(|stage_of| stage_of.get(self.count(stage))) else {
            return false;
        };
        let has_clock = self.clock.is_none_or(|clock| clock == load.clock);
        let has_enable = match &controls.enable {
            Some(pin) => (self.enables.get(pin)).is_none_or(|known| *known == load.enable),
            None => load.enable.is_empty(),
        };
        let has_reset = match &controls.reset {
            Some(pin) => (self.resets.get(pin)).is_none_or(|known| *known == load.reset),
            None => load.reset.is_none(),
        };
        has_clock && has_enable && has_reset
    }

    pub(super) fn add(&mut self, registers: &Registers, stage: Stage, load: &Load<'m>) {
        debug_assert!(self.accepts(registers, stage, load));
        let count = self.counts.entry(stage).or_default();
        let controls = &registers.stages[&stage][*count];
        *count += 1;
        self.clock = Some(load.clock);
        if let Some(pin) = &controls.enable {
            self.enables.insert(pin.clone(), load.enable.clone());
        }
        if let Some(pin) = &controls.reset {
            self.resets.insert(pin.clone(), load.reset.clone());
        }
    }
}
