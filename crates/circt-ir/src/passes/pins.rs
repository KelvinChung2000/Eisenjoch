use std::collections::HashMap;

use crate::ffi::Api;
use crate::operation::Operation;
use crate::view::{HwModule, OpKind, Type};
use crate::wiring::Bit;

/// The condition that a net has the level `active`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Literal<'m> {
    pub(super) bit: Bit<'m>,
    pub(super) active: bool,
}

impl<'m> Literal<'m> {
    /// Looks through the inverters in front of `bit`.
    pub(super) fn of(api: &'static Api, mut bit: Bit<'m>, mut active: bool) -> Self {
        while let Bit::Signal { value, index } = bit {
            let Some(operation) = value.defining_operation(api) else {
                break;
            };
            bit = match (OpKind::read(operation), operation.operands().as_slice()) {
                (Some(OpKind::ClockInverter), &[clock]) => {
                    active = !active;
                    Bit::of(api, clock, 0)
                }
                (Some(OpKind::Xor), &[left, right]) => {
                    let [left, right] = [left, right].map(|side| Bit::of(api, side, index));
                    let (inverted, other) = match (left, right) {
                        (Bit::Constant(inverted), other) | (other, Bit::Constant(inverted)) => {
                            (inverted, other)
                        }
                        _ => break,
                    };
                    active ^= inverted;
                    other
                }
                _ => break,
            };
        }
        Self { bit, active }
    }

    pub(super) fn negated(self) -> Self {
        Self {
            active: !self.active,
            ..self
        }
    }
}

/// Holds if one of its literals does.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct Clause<'m>(pub(super) Vec<Literal<'m>>);

impl<'m> From<Literal<'m>> for Clause<'m> {
    fn from(literal: Literal<'m>) -> Self {
        Self(vec![literal])
    }
}

/// The products of clauses that each fulfil a condition.
pub(super) type Condition<'m> = Vec<Vec<Clause<'m>>>;

/// The data of one bit, with the muxes that remain in front of it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) enum Data<'m> {
    Bit(Bit<'m>),
    Mux {
        select: Literal<'m>,
        high: Box<Data<'m>>,
        low: Box<Data<'m>>,
    },
}

impl Data<'_> {
    fn constant(&self) -> Option<bool> {
        match self {
            Self::Bit(bit) => bit.constant(),
            Self::Mux { .. } => None,
        }
    }
}

/// What the pins of a flip-flop do to one bit. The reset outranks the enable.
pub(super) struct Pins<'m> {
    /// The value of the reset, and the condition that activates it.
    pub(super) reset: Option<(bool, Condition<'m>)>,
    /// The bit loads `data` if all of the clauses hold.
    pub(super) enable: Vec<Clause<'m>>,
    pub(super) data: Data<'m>,
}

/// Where an op reads a bit.
#[derive(Clone, Copy)]
pub(super) struct Reader<'m> {
    pub(super) operation: Operation<'m>,
    pub(super) operand: usize,
    pub(super) index: u32,
}

struct Readers<'m> {
    count: usize,
    last: Reader<'m>,
    /// Whether all of them are operands of one op.
    are_together: bool,
}

/// The muxes of a module.
pub(super) struct Muxes<'m> {
    api: &'static Api,
    readers: HashMap<Bit<'m>, Readers<'m>>,
}

impl<'m> Muxes<'m> {
    pub(super) fn of(module: HwModule<'m>) -> Self {
        let api = module.operation().api;
        let mut readers: HashMap<Bit<'m>, Readers<'m>> = HashMap::new();
        for operation in module.operation().body() {
            if Bit::is_wiring(operation) {
                continue;
            }
            for (operand, value) in operation.operands().into_iter().enumerate() {
                if matches!(Type::of(api, value), Some(Type::Memory { .. })) {
                    continue;
                }
                for (index, bit) in (0..).zip(Bit::all(api, value)) {
                    let last = Reader {
                        operation,
                        operand,
                        index,
                    };
                    let known = readers.entry(bit).or_insert(Readers {
                        count: 0,
                        last,
                        are_together: true,
                    });
                    known.count += 1;
                    known.are_together &= known.last.operation == operation;
                    known.last = last;
                }
            }
        }
        Self { api, readers }
    }

    pub(super) fn is_read(&self, bit: Bit<'m>) -> bool {
        self.readers.contains_key(&bit)
    }

    /// The one place that reads the bit, if there are no others.
    pub(super) fn sole_reader(&self, bit: Bit<'m>) -> Option<Reader<'m>> {
        let readers = self.readers.get(&bit)?;
        (readers.count == 1).then_some(readers.last)
    }

    /// The one op that reads the bit, and the number of places where it does.
    pub(super) fn sole_operation(&self, bit: Bit<'m>) -> Option<(Operation<'m>, usize)> {
        let readers = self.readers.get(&bit)?;
        (readers.are_together).then_some((readers.last.operation, readers.count))
    }

    /// Takes in the muxes in front of the data, the outermost one first. A constant
    /// that an outer mux can hold back resets the bit only while it is enabled.
    pub(super) fn absorb(&self, pins: &mut Pins<'m>, held: Bit<'m>, can_reset: bool) {
        let held = Data::Bit(held);
        loop {
            if pins.data == held {
                pins.data = Data::Bit(Bit::Constant(false));
                pins.enable = vec![Clause(Vec::new())];
                return;
            }
            let Some((select, [high, low])) = self.arms(&pins.data) else {
                return;
            };
            if high == low {
                pins.data = high;
                continue;
            }
            if let Bit::Constant(constant) = select.bit {
                pins.data = if constant == select.active { high } else { low };
                continue;
            }
            if high.constant().is_some() && low.constant().is_some() {
                return;
            }
            let arms = [(select, &high, &low), (select.negated(), &low, &high)];
            let resets_to = |data: &Data<'m>| {
                let value = data.constant().filter(|_| can_reset)?;
                let known = pins.reset.as_ref().map(|(known, _)| *known);
                (known.unwrap_or(value) == value).then_some(value)
            };
            let reset = arms
                .iter()
                .find_map(|(when, arm, other)| Some((*when, resets_to(arm)?, *other)));
            if let Some((when, value, other)) = reset {
                let products = &mut pins.reset.get_or_insert((value, Vec::new())).1;
                products.push([pins.enable.as_slice(), &[when.into()]].concat());
                pins.data = other.clone();
                continue;
            }
            if let Some((when, _, other)) = arms.into_iter().find(|(_, arm, _)| **arm == held) {
                pins.enable.push(when.negated().into());
                pins.data = other.clone();
                continue;
            }
            let known = pins.enable.len();
            let data = self.without_holds(&pins.data, &held, &mut Vec::new(), &mut pins.enable);
            if pins.enable.len() == known {
                return;
            }
            pins.data = data.unwrap_or(Data::Bit(Bit::Constant(false)));
        }
    }

    /// The data without the arms that hold the bit, or `None` if every arm does. Each
    /// such arm adds a clause that says when the data does not come from there. A mux
    /// that something else reads as well stays whole.
    fn without_holds(
        &self,
        data: &Data<'m>,
        held: &Data<'m>,
        path: &mut Vec<Literal<'m>>,
        loads: &mut Vec<Clause<'m>>,
    ) -> Option<Data<'m>> {
        if data == held {
            let leaves = path.iter().map(|literal| literal.negated());
            loads.push(Clause(leaves.collect()));
            return None;
        }
        let whole = || Some(data.clone());
        if matches!(data, Data::Bit(bit) if self.sole_reader(*bit).is_none()) {
            return whole();
        }
        let Some((select, [high, low])) = self.arms(data) else {
            return whole();
        };
        let decided = match select.bit {
            Bit::Constant(constant) => Some(constant == select.active),
            _ => path
                .iter()
                .find(|literal| literal.bit == select.bit)
                .map(|literal| literal.active == select.active),
        };
        if let Some(is_high) = decided {
            let arm = if is_high { &high } else { &low };
            return self.without_holds(arm, held, path, loads);
        }
        let mut arm = |when, arm| {
            path.push(when);
            let arm = self.without_holds(arm, held, path, loads);
            path.pop();
            arm
        };
        match (arm(select, &high), arm(select.negated(), &low)) {
            (Some(new_high), Some(new_low)) if new_high == high && new_low == low => whole(),
            (Some(high), Some(low)) => Some(Data::Mux {
                select,
                high: Box::new(high),
                low: Box::new(low),
            }),
            (high, low) => high.or(low),
        }
    }

    /// The select of the mux that makes the data, and the arms for a high and a low
    /// select.
    pub(super) fn arms(&self, data: &Data<'m>) -> Option<(Literal<'m>, [Data<'m>; 2])> {
        let api = self.api;
        let (value, index) = match data {
            Data::Mux { select, high, low } => {
                return Some((*select, [high.as_ref().clone(), low.as_ref().clone()]));
            }
            Data::Bit(Bit::Constant(_)) => return None,
            Data::Bit(Bit::Signal { value, index }) => (*value, *index),
        };
        let operation = value.defining_operation(api)?;
        if OpKind::read(operation)? != OpKind::Mux {
            return None;
        }
        let &[select, high, low] = operation.operands().as_slice() else {
            unreachable!("a verified mux has three operands")
        };
        let select = Literal::of(api, Bit::of(api, select, 0), true);
        Some((
            select,
            [high, low].map(|arm| Data::Bit(Bit::of(api, arm, index))),
        ))
    }
}
