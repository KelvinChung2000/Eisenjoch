use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use rustc_hash::FxHashMap;

use super::super::map_memories::model::Clock;
use super::super::nets::Nets;
use super::super::pins::{Clause, Condition, Data, Literal, Muxes, Pins};
use super::term::Term;
use crate::description::operator::Operator;
use crate::description::Trigger;
use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::rewrite::Rewriter;
use crate::target::Extent;
use crate::view::{HwModule, OpKind, ResetKind};
use crate::wiring::Bit;

pub(in crate::passes) const ZERO: Bit<'static> = Bit::Constant(false);

/// The bits of the design that each bit of a word in a cell shows.
pub(in crate::passes) type Shown<'m> = Vec<Vec<Bit<'m>>>;

/// A bit that a match needs at some place of a cell, or `None` for any level.
pub(super) type Want<'m> = Option<Data<'m>>;

/// What the registers of one word have in common.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::passes) struct Load<'m> {
    pub(in crate::passes) trigger: Trigger,
    pub(in crate::passes) clock: Clock<'m>,
    pub(in crate::passes) enable: Vec<Clause<'m>>,
    pub(in crate::passes) reset: Option<Condition<'m>>,
    pub(in crate::passes) is_asynchronous: bool,
}

/// What the register of one bit holds before the first clock edge and after a reset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::passes) struct Levels {
    pub(in crate::passes) start: Option<bool>,
    pub(in crate::passes) reset: Option<bool>,
}

struct Loaded<'m> {
    load: Load<'m>,
    levels: Levels,
    data: Data<'m>,
}

/// The registers whose outputs are the bits of a word.
pub(super) struct InFront<'m> {
    pub(super) load: Load<'m>,
    pub(super) levels: Vec<Option<Levels>>,
    pub(super) data: Vec<Want<'m>>,
    /// Whether the registers have other readers, which keep their own copy.
    pub(super) is_shared: bool,
}

/// The registers behind a word.
#[derive(Clone)]
pub(in crate::passes) struct Behind<'m> {
    pub(in crate::passes) load: Load<'m>,
    /// The outputs of the registers that hold each bit of the word.
    pub(in crate::passes) held: Shown<'m>,
    pub(in crate::passes) levels: Vec<Vec<Levels>>,
    /// The outputs of the muxes in front of them.
    muxes: Vec<Bit<'m>>,
}

/// The registers that cells hold.
#[derive(Clone, Default)]
pub(in crate::passes) struct Taken<'m> {
    /// The outputs of the registers. What they load is not there any more.
    pub(in crate::passes) registers: HashSet<Bit<'m>>,
    /// The outputs of the muxes in front of them.
    muxes: HashSet<Bit<'m>>,
}

impl<'m> Taken<'m> {
    pub(in crate::passes) fn add(&mut self, behind: &Behind<'m>) {
        let held = behind.held.iter().flatten();
        let held = held.filter(|bit| bit.constant().is_none());
        self.registers.extend(held);
        self.muxes.extend(&behind.muxes);
    }

    pub(super) fn extend(&mut self, other: &Self) {
        self.registers.extend(&other.registers);
        self.muxes.extend(&other.muxes);
    }
}

/// The operators and the registers of a module, as a match looks at them.
pub(in crate::passes) struct Design<'m> {
    pub(in crate::passes) api: &'static Api,
    pub(in crate::passes) muxes: Muxes<'m>,
    /// The registers in the cells that are complete.
    pub(in crate::passes) taken: Taken<'m>,
    /// The bits of the words that a match has looked at.
    words: RefCell<FxHashMap<Value<'m>, Rc<[Bit<'m>]>>>,
}

impl<'m> Design<'m> {
    pub(in crate::passes) fn new(api: &'static Api, muxes: Muxes<'m>) -> Self {
        Self {
            api,
            muxes,
            taken: Taken::default(),
            words: RefCell::default(),
        }
    }

    fn word(&self, value: Value<'m>) -> Rc<[Bit<'m>]> {
        let mut words = self.words.borrow_mut();
        let word = words.entry(value);
        let word = word.or_insert_with(|| Bit::all(self.api, value).collect());
        Rc::clone(word)
    }

    /// What the register of the bit `held` loads. A constant arm of a mux can become a
    /// reset if `can_reset` allows it.
    fn loaded(&self, held: Bit<'m>, can_reset: bool) -> Option<Loaded<'m>> {
        let Bit::Signal { value, index } = held else {
            return None;
        };
        let operation = value.defining_operation(self.api)?;
        let register = match OpKind::read(operation)? {
            OpKind::Register(register) => register,
            OpKind::Instance { module, .. } if module.starts_with(HwModule::LATCH) => {
                return Some(self.latched(operation, index));
            }
            _ => return None,
        };
        let start = register.preset.as_ref();
        let literal = |signal| Literal::of(self.api, Bit::of(self.api, signal, 0), true);
        let mut pins = Pins {
            reset: None,
            enable: Vec::from_iter(register.enable.map(|enable| literal(enable).into())),
            data: Data::Bit(Bit::of(self.api, register.next, index)),
        };
        let mut is_asynchronous = false;
        if let Some(reset) = register.reset {
            let level = Bit::of(self.api, reset.value, index).constant()?;
            is_asynchronous = reset.kind == ResetKind::Asynchronous;
            pins.reset = Some((level, vec![vec![literal(reset.signal).into()]]));
        }
        self.muxes
            .absorb(&mut pins, held, can_reset && !is_asynchronous);
        let levels = Levels {
            start: start.map(|preset| preset.value().bit(index.into())),
            reset: pins.reset.as_ref().map(|(level, _)| *level),
        };
        let load = Load {
            trigger: Trigger::Edge,
            clock: Clock::of(self.api, register.clock),
            enable: pins.enable,
            reset: pins.reset.map(|(_, condition)| condition),
            is_asynchronous,
        };
        Some(Loaded {
            load,
            levels,
            data: pins.data,
        })
    }

    fn latched(&self, latch: Operation<'m>, index: u32) -> Loaded<'m> {
        let &[enable, data] = latch.operands().as_slice() else {
            unreachable!("a latch has an enable and data")
        };
        Loaded {
            load: Load {
                trigger: Trigger::Level,
                clock: Clock::of(self.api, enable),
                enable: Vec::new(),
                reset: None,
                is_asynchronous: false,
            },
            levels: Levels {
                start: None,
                reset: None,
            },
            data: Data::Bit(Bit::of(self.api, data, index)),
        }
    }

    /// The registers whose outputs are the bits of a word, and what they load. A
    /// constant bit has to be what the registers of the cell always hold.
    pub(super) fn in_front(
        &self,
        word: &[Want<'m>],
        own: &Taken<'m>,
        can_reset: bool,
    ) -> Option<InFront<'m>> {
        let mut common: Option<Load<'m>> = None;
        let mut levels = Vec::with_capacity(word.len());
        let mut data = Vec::with_capacity(word.len());
        let mut is_shared = false;
        for want in word {
            let bit = match want {
                None => {
                    levels.push(None);
                    data.push(None);
                    continue;
                }
                Some(Data::Mux { .. }) => return None,
                Some(Data::Bit(bit)) => *bit,
            };
            if let Bit::Constant(level) = bit {
                levels.push(Some(Levels {
                    start: Some(level),
                    reset: Some(level),
                }));
                data.push(want.clone());
                continue;
            }
            if self.taken.registers.contains(&bit) || own.registers.contains(&bit) {
                return None;
            }
            let loaded = self.loaded(bit, can_reset)?;
            if *common.get_or_insert_with(|| loaded.load.clone()) != loaded.load {
                return None;
            }
            is_shared |= self.muxes.sole_operation(bit).is_none();
            levels.push(Some(loaded.levels));
            data.push(Some(loaded.data));
        }
        Some(InFront {
            load: common?,
            levels,
            data,
            is_shared,
        })
    }

    /// The one op that reads the bit, and the number of places where it does. The mux
    /// that holds a register in a cell does not count.
    pub(in crate::passes) fn sole_operation(
        &self,
        bit: Bit<'m>,
        own: &Taken<'m>,
    ) -> Option<(Operation<'m>, usize)> {
        if !self.is_in_cell(bit, own) {
            return self.muxes.sole_operation(bit);
        }
        let mut readers = self.readers(bit, own).into_iter();
        let first = readers.next()?;
        readers.next().is_none().then_some(first)
    }

    pub(in crate::passes) fn is_read(&self, bit: Bit<'m>, own: &Taken<'m>) -> bool {
        match self.is_in_cell(bit, own) {
            _ if bit.constant().is_some() => false,
            true => !self.readers(bit, own).is_empty(),
            false => self.muxes.is_read(bit),
        }
    }

    fn is_in_cell(&self, bit: Bit<'m>, own: &Taken<'m>) -> bool {
        self.taken.registers.contains(&bit) || own.registers.contains(&bit)
    }

    /// The ops that read the output of a register in a cell, each with the number of
    /// places where it does.
    fn readers(&self, bit: Bit<'m>, own: &Taken<'m>) -> Vec<(Operation<'m>, usize)> {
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
                let count = self.places(user, bit, own);
                if count > 0 {
                    readers.push((user, count));
                }
            }
        }
        readers
    }

    /// The places where an op reads the bit, without the muxes that a cell took in.
    fn places(&self, reader: Operation<'m>, bit: Bit<'m>, own: &Taken<'m>) -> usize {
        let is_mux = OpKind::read(reader) == Some(OpKind::Mux);
        let is_taken = |operand: usize, index: u32| {
            let output = |value| Bit::Signal { value, index };
            let is_inside = |bit| self.taken.muxes.contains(&bit) || own.muxes.contains(&bit);
            is_mux && operand > 0 && is_inside(output(reader.results()[0]))
        };
        let operands = reader.operands().into_iter().enumerate();
        let counts = operands.map(|(operand, value)| {
            let word = self.word(value);
            let bits = (0..).zip(word.iter());
            let reads = bits.filter(|(_, other)| **other == bit);
            reads
                .filter(|(index, _)| !is_taken(operand, *index))
                .count()
        });
        counts.sum()
    }

    /// The registers that hold every used bit of a word, if nothing else reads it.
    pub(in crate::passes) fn behind(
        &self,
        word: &[Vec<Bit<'m>>],
        own: &Taken<'m>,
    ) -> Option<Behind<'m>> {
        let mut common: Option<Load<'m>> = None;
        let mut held: Vec<Vec<Bit<'m>>> = Vec::with_capacity(word.len());
        let mut levels: Vec<Vec<Levels>> = Vec::with_capacity(word.len());
        let mut muxes = Vec::new();
        for (index, bits) in word.iter().enumerate() {
            if index > 0 && *bits == word[index - 1] {
                held.push(held[index - 1].clone());
                levels.push(levels[index - 1].clone());
                continue;
            }
            let (mut registers, mut loads) = (Vec::new(), Vec::new());
            for bit in bits.iter().filter(|bit| self.is_read(**bit, own)) {
                for register in self.holders(*bit, own, &mut muxes)? {
                    let loaded = self.loaded(register, true)?;
                    let is_alike =
                        *common.get_or_insert_with(|| loaded.load.clone()) == loaded.load;
                    if !is_alike || loaded.data != Data::Bit(*bit) {
                        return None;
                    }
                    if !registers.contains(&register) {
                        registers.push(register);
                        loads.push(loaded.levels);
                    }
                }
            }
            held.push(registers);
            levels.push(loads);
        }
        Some(Behind {
            load: common?,
            held,
            levels,
            muxes,
        })
    }

    /// The register bits that every reader of `bit` leads to, through the arms of
    /// `muxes`.
    fn holders(
        &self,
        bit: Bit<'m>,
        own: &Taken<'m>,
        muxes: &mut Vec<Bit<'m>>,
    ) -> Option<Vec<Bit<'m>>> {
        let (reader, count) = self.sole_operation(bit, own)?;
        let operands = reader.operands();
        let places = |word: Value<'m>| {
            let word = self.word(word);
            let bits = (0..).zip(word.iter());
            let bits = bits.filter(|(_, other)| **other == bit);
            bits.map(|(index, _)| index).collect::<Vec<u32>>()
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
                held.extend(self.holders(next, own, muxes)?);
            }
        }
        Some(held)
    }

    /// Whether `reader` is the only op that reads the bits, and does so in the word of
    /// its operand `operand` alone.
    pub(in crate::passes) fn only_reads(
        &self,
        reader: Operation<'m>,
        operand: usize,
        bits: &[Vec<Bit<'m>>],
        own: &Taken<'m>,
    ) -> bool {
        let word = self.word(reader.operands()[operand]);
        let mut bits = bits.chunk_by(PartialEq::eq).flat_map(|alike| &alike[0]);
        bits.all(|bit| {
            let count = word.iter().filter(|other| *other == bit).count();
            !self.is_read(*bit, own) || self.sole_operation(*bit, own) == Some((reader, count))
        })
    }
}

/// An operator of a design in the words of a cell.
pub(super) struct Computed<'m> {
    pub(super) shown: Shown<'m>,
    /// The bits that each operand needs.
    pub(super) operands: Vec<Vec<Want<'m>>>,
}

impl<'m> Computed<'m> {
    /// Reads an op as an operator with a result of `width` bits, whose operands have
    /// the widths `operands`. Returns `None` if the result needs more bits.
    ///
    /// The result is the exact integer where the op has room for it. The cell then
    /// shows the bits above it too. Otherwise only the low bits agree.
    pub(super) fn read(
        api: &'static Api,
        operation: Operation<'m>,
        operator: Operator,
        width: u32,
    ) -> Option<Self> {
        let value = operation.results()[0];
        let kept = value.width(api);
        let terms = operation.operands().into_iter();
        let terms: Vec<_> = terms.map(|operand| Term::of(api, operand)).collect();
        let extents: Vec<_> = terms.iter().map(Term::extent).collect();
        let extent = operator.extent(&extents);
        let is_exact = extent.width <= kept;
        let bit = |index| Bit::Signal { value, index };
        if !is_exact {
            let bits = (0..width).map(|index| match index < kept {
                true => vec![bit(index)],
                false => Vec::new(),
            });
            let operands = terms.iter().map(|term| {
                let low = term.extended(kept).into_iter();
                let low = low.map(|bit| Some(Data::Bit(bit)));
                let mut wants: Vec<_> = low.collect();
                wants.resize(width as usize, None);
                wants
            });
            return (kept <= width).then(|| Self {
                shown: bits.collect(),
                operands: operands.collect(),
            });
        }
        let Extent {
            width: used,
            signed,
        } = extent;
        let has_room = match signed {
            true => used <= width,
            false => used < width || kept <= width,
        };
        let first_copy = used - u32::from(signed && used > 0);
        let above: Vec<_> = (first_copy..kept)
            .map(bit)
            .chain((!signed).then_some(ZERO))
            .collect();
        let bits = (0..width).map(|index| match index < first_copy {
            true => vec![bit(index)],
            false => above.clone(),
        });
        let operands = terms.iter().map(|term| {
            let bits = term.extended(width).into_iter();
            bits.map(|bit| Some(Data::Bit(bit))).collect()
        });
        has_room.then(|| Self {
            shown: bits.collect(),
            operands: operands.collect(),
        })
    }
}

/// The bits of a word that a match needs, each as a net.
pub(super) fn nets_of<'m>(
    rewriter: &Rewriter<'m>,
    nets: &mut Nets<'m>,
    word: &[Want<'m>],
) -> Vec<Bit<'m>> {
    let bits = word.iter().map(|want| match want {
        None => ZERO,
        Some(Data::Bit(bit)) => *bit,
        Some(data) => {
            let net = nets.data(rewriter, data);
            Bit::of(rewriter.api(), net, 0)
        }
    });
    bits.collect()
}
