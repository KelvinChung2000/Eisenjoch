use std::collections::HashSet;
use std::iter;

use super::super::map_memories::model::Clock;
use super::super::pins::{Data, Literal, Muxes, Pins};
use super::block::Load;
use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::technology::multiplier::Registers;
use crate::view::{OpKind, ResetKind};
use crate::wiring::Bit;

/// Finds the registers of a design that a block could hold.
pub(super) struct RegisterFinder<'a, 'm> {
    pub(super) api: &'static Api,
    pub(super) muxes: &'a Muxes<'m>,
    pub(super) registers: &'a Registers,
    /// The outputs of the registers behind a product or a sum that a block holds. What
    /// they load is not there any more.
    pub(super) held: HashSet<Bit<'m>>,
    /// The outputs of the muxes between such a sum and its register.
    pub(super) taken: HashSet<Bit<'m>>,
}

/// The registers behind a word.
pub(super) struct Behind<'m> {
    pub(super) load: Load<'m>,
    /// The outputs of the registers that hold each bit of the word.
    pub(super) held: Vec<Vec<Bit<'m>>>,
    /// The outputs of the muxes in front of them.
    muxes: Vec<Bit<'m>>,
}

impl<'m> RegisterFinder<'_, 'm> {
    /// What the register of the bit `held` loads, if it starts and resets as those of a
    /// block do. A constant arm of a mux can become a reset if `can_reset` allows it.
    fn loaded(&self, held: Bit<'m>, can_reset: bool) -> Option<(Load<'m>, Data<'m>)> {
        let Bit::Signal { value, index } = held else {
            return None;
        };
        let Some(OpKind::Register(register)) = OpKind::read(value.defining_operation(self.api)?)
        else {
            return None;
        };
        let start = register.preset.as_ref();
        let start = start.map(|preset| preset.value().bit(index.into()));
        if start.is_some() && start != self.registers.start {
            return None;
        }
        let literal = |signal| Literal::of(self.api, Bit::of(self.api, signal, 0), true);
        let mut pins = Pins {
            reset: None,
            enable: Vec::from_iter(register.enable.map(|enable| literal(enable).into())),
            data: Data::Bit(Bit::of(self.api, register.next, index)),
        };
        if let Some(reset) = register.reset {
            let value = Bit::of(self.api, reset.value, index).constant()?;
            if reset.kind == ResetKind::Asynchronous {
                return None;
            }
            pins.reset = Some((value, vec![vec![literal(reset.signal).into()]]));
        }
        self.muxes.absorb(&mut pins, held, can_reset);
        let clock = Clock::of(self.api, register.clock);
        let level = pins.reset.as_ref().map(|(level, _)| *level);
        let fits = clock.literal.active && (level.is_none() || level == self.registers.reset);
        let load = Load {
            clock,
            enable: pins.enable,
            reset: pins.reset.map(|(_, condition)| condition),
        };
        fits.then_some((load, pins.data))
    }

    /// Records that a block holds the registers.
    pub(super) fn take(&mut self, behind: &Behind<'m>) {
        self.held.extend(behind.held.iter().flatten());
        self.taken.extend(&behind.muxes);
    }

    /// The one op that reads the bit, and the number of places where it does. The mux
    /// that holds a register in a block does not count.
    pub(super) fn sole_operation(&self, bit: Bit<'m>) -> Option<(Operation<'m>, usize)> {
        if !self.held.contains(&bit) {
            return self.muxes.sole_operation(bit);
        }
        let mut readers = self.readers(bit).into_iter();
        let first = readers.next()?;
        readers.next().is_none().then_some(first)
    }

    pub(super) fn is_read(&self, bit: Bit<'m>) -> bool {
        match self.held.contains(&bit) {
            true => !self.readers(bit).is_empty(),
            false => self.muxes.is_read(bit),
        }
    }

    /// The ops that read the output of a register in a block, each with the number of
    /// places where it does.
    fn readers(&self, bit: Bit<'m>) -> Vec<(Operation<'m>, usize)> {
        let Bit::Signal { value, .. } = bit else {
            return Vec::new();
        };
        let mut open = vec![value];
        let mut visited = HashSet::new();
        let mut readers = Vec::new();
        while let Some(value) = open.pop() {
            for user in value.users(self.api) {
                if !visited.insert(user.raw) {
                    continue;
                }
                if Bit::is_wiring(user) {
                    open.extend(user.results());
                    continue;
                }
                let count = self.places(user, bit);
                if count > 0 {
                    readers.push((user, count));
                }
            }
        }
        readers
    }

    /// The places where an op reads the bit, without the muxes that a block took in.
    fn places(&self, reader: Operation<'m>, bit: Bit<'m>) -> usize {
        let is_mux = OpKind::read(reader) == Some(OpKind::Mux);
        let is_taken = |operand: usize, index: u32| {
            let output = |value| Bit::Signal { value, index };
            is_mux && operand > 0 && self.taken.contains(&output(reader.results()[0]))
        };
        let operands = reader.operands().into_iter().enumerate();
        let reads = operands.flat_map(|(operand, value)| {
            let bits = (0..).zip(Bit::all(self.api, value));
            bits.filter(move |(_, other)| *other == bit)
                .map(move |(index, _)| (operand, index))
        });
        reads
            .filter(|(operand, index)| !is_taken(*operand, *index))
            .count()
    }

    /// The registers whose outputs are the bits of a word, and what they load. A
    /// constant bit has to be what the registers of a block always hold.
    pub(super) fn in_front(
        &self,
        word: &[Bit<'m>],
        can_reset: bool,
    ) -> Option<(Load<'m>, Vec<Data<'m>>)> {
        let mut common: Option<Load<'m>> = None;
        let mut data = Vec::with_capacity(word.len());
        for bit in word {
            if bit.constant().is_some() {
                data.push(Data::Bit(*bit));
                continue;
            }
            if self.held.contains(bit) {
                return None;
            }
            let (load, next) = self.loaded(*bit, can_reset)?;
            if *common.get_or_insert_with(|| load.clone()) != load {
                return None;
            }
            data.push(next);
        }
        let common = common?;
        let mut constants = word.iter().filter_map(|bit| bit.constant());
        let stays = |level: bool| {
            self.registers.start == Some(level)
                && (common.reset.is_none() || self.registers.reset == Some(level))
        };
        constants.all(stays).then_some((common, data))
    }

    /// The number of registers in a row whose outputs lead to the bits of a word.
    pub(super) fn depth(&self, word: &[Bit<'m>]) -> usize {
        let next = |word: &Vec<Bit<'m>>| {
            let (_, data) = self.in_front(word, false)?;
            let bits = data.into_iter().map(|data| match data {
                Data::Bit(bit) => Some(bit),
                Data::Mux { .. } => None,
            });
            bits.collect::<Option<Vec<_>>>()
        };
        let stages = (self.registers.stages.values()).map(Vec::len).max();
        let words = iter::successors(Some(word.to_vec()), next);
        words.skip(1).take(stages.unwrap_or(0)).count()
    }

    /// The registers that hold every used bit of a word, if nothing else reads it. Each
    /// bit of the word is known by several bits of the design.
    pub(super) fn behind(&self, word: &[Vec<Bit<'m>>]) -> Option<Behind<'m>> {
        let mut common: Option<Load<'m>> = None;
        let mut held = vec![Vec::new(); word.len()];
        let mut muxes = Vec::new();
        for (bits, held) in word.iter().zip(&mut held) {
            for bit in bits.iter().filter(|bit| self.is_read(**bit)) {
                for register in self.holders(*bit, &mut muxes)? {
                    let (load, data) = self.loaded(register, true)?;
                    let is_alike = *common.get_or_insert_with(|| load.clone()) == load;
                    if !is_alike || data != Data::Bit(*bit) {
                        return None;
                    }
                    if !held.contains(&register) {
                        held.push(register);
                    }
                }
            }
        }
        Some(Behind {
            load: common?,
            held,
            muxes,
        })
    }

    /// The register bits that every reader of `bit` leads to, through the arms of
    /// `muxes`.
    fn holders(&self, bit: Bit<'m>, muxes: &mut Vec<Bit<'m>>) -> Option<Vec<Bit<'m>>> {
        let (reader, count) = self.sole_operation(bit)?;
        let operands = reader.operands();
        let places = |word: Value<'m>| {
            let bits = (0..).zip(Bit::all(self.api, word));
            bits.filter(|(_, other)| *other == bit)
                .map(|(index, _)| index)
                .collect::<Vec<u32>>()
        };
        let (indices, is_register) = match OpKind::read(reader)? {
            OpKind::Mux => ([places(operands[1]), places(operands[2])].concat(), false),
            OpKind::Register(register) => (places(register.next), true),
            _ => return None,
        };
        if indices.len() != count {
            return None;
        }
        let value = reader.results()[0];
        let mut held = Vec::new();
        for index in indices {
            let next = Bit::Signal { value, index };
            if is_register {
                held.push(next);
            } else {
                muxes.push(next);
                held.extend(self.holders(next, muxes)?);
            }
        }
        Some(held)
    }
}
