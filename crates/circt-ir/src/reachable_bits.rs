use std::collections::{HashMap, HashSet, VecDeque};

use num_bigint::BigUint;

use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::view::{HwModule, Latch, OpKind, Predicate, Type};

/// The bits of a word that can be zero, and those that can be one. Nothing has given a
/// value yet to a bit that can be neither.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reachable {
    zero: BigUint,
    one: BigUint,
}

pub(crate) fn ones(width: u32) -> BigUint {
    (BigUint::from(1_u8) << width) - 1_u8
}

impl Reachable {
    const NOTHING: Self = Self {
        zero: BigUint::ZERO,
        one: BigUint::ZERO,
    };

    fn anything(width: u32) -> Self {
        Self {
            zero: ones(width),
            one: ones(width),
        }
    }

    fn only(width: u32, value: &BigUint) -> Self {
        Self {
            zero: ones(width) ^ value,
            one: value.clone(),
        }
    }

    fn flag(can_be_false: bool, can_be_true: bool) -> Self {
        Self {
            zero: can_be_false.into(),
            one: can_be_true.into(),
        }
    }

    fn or(&self, other: &Self) -> Self {
        Self {
            zero: &self.zero | &other.zero,
            one: &self.one | &other.one,
        }
    }

    fn map(&self, change: impl Fn(&BigUint) -> BigUint) -> Self {
        Self {
            zero: change(&self.zero),
            one: change(&self.one),
        }
    }

    fn can_be_true(&self) -> bool {
        self.one.bit(0)
    }

    fn can_be_false(&self) -> bool {
        self.zero.bit(0)
    }

    /// The bits that take both values.
    pub(crate) fn variable(&self) -> BigUint {
        &self.zero & &self.one
    }

    /// The bits that are always one, where the bit is not variable.
    pub(crate) fn one(&self) -> &BigUint {
        &self.one
    }

    fn equals(&self, other: &Self) -> Self {
        let differs = (&self.one & &other.zero) | (&self.zero & &other.one);
        let agrees = (&self.one & &other.one) | (&self.zero & &other.zero);
        let every = &self.zero | &self.one;
        Self::flag(differs != BigUint::ZERO, agrees == every)
    }
}

/// The values that each integer of a module can take from the start on. Every register
/// and every latch starts with its preset, or with zero as in a device and in a two-state
/// simulator. After that, only a load or a reset that can happen changes the state.
pub(crate) struct ReachableBits<'m> {
    api: &'static Api,
    values: HashMap<Value<'m>, Reachable>,
}

impl<'m> ReachableBits<'m> {
    pub(crate) fn of(module: HwModule<'m>) -> Self {
        let mut reachable = Self {
            api: module.operation().api,
            values: HashMap::new(),
        };
        let operations: Vec<_> = module.operation().body().collect();
        reachable.propagate(operations.iter().copied());
        let mut loops = Vec::new();
        for operation in operations {
            for result in operation.results() {
                if !reachable.has_value(result) {
                    let anything = Reachable::anything(result.width(reachable.api));
                    reachable.values.insert(result, anything);
                    loops.extend(result.users(reachable.api));
                }
            }
        }
        reachable.propagate(loops.into_iter());
        reachable
    }

    fn propagate(&mut self, operations: impl Iterator<Item = Operation<'m>>) {
        let mut pending: VecDeque<_> = operations.collect();
        let mut waiting: HashSet<_> = pending.iter().copied().collect();
        while let Some(operation) = pending.pop_front() {
            waiting.remove(&operation);
            for result in operation.results() {
                let Some(Type::Integer { width }) = Type::of(self.api, result) else {
                    continue;
                };
                let known = self.value(result);
                let next = known.or(&self.next(operation, width));
                if next == known {
                    continue;
                }
                self.values.insert(result, next);
                for user in result.users(self.api) {
                    if waiting.insert(user) {
                        pending.push_back(user);
                    }
                }
            }
        }
    }

    /// Whether every bit of an integer takes a value. A bit on a combinational loop takes
    /// none.
    fn has_value(&self, value: Value<'m>) -> bool {
        match Type::of(self.api, value) {
            Some(Type::Integer { width }) => {
                let Reachable { zero, one } = self.value(value);
                zero | one == ones(width)
            }
            _ => true,
        }
    }

    pub(crate) fn value(&self, value: Value<'m>) -> Reachable {
        match (self.values.get(&value), Type::of(self.api, value)) {
            (Some(known), _) => known.clone(),
            (None, Some(Type::Integer { width }))
                if value.defining_operation(self.api).is_none() =>
            {
                Reachable::anything(width)
            }
            _ => Reachable::NOTHING,
        }
    }

    /// The bits that the integer result of `operation` takes, for what is known so far.
    fn next(&self, operation: Operation<'m>, width: u32) -> Reachable {
        if let Some(latch) = Latch::read(operation) {
            let start = Reachable::only(width, &BigUint::ZERO);
            return start.or(&self.loaded(Some(latch.enable), latch.data));
        }
        let Some(kind) = OpKind::read(operation) else {
            return Reachable::anything(width);
        };
        let operands = operation.operands();
        let values = || operands.iter().map(|operand| self.value(*operand));
        match kind {
            OpKind::Register(register) => {
                let preset = register.preset.as_ref().map(|preset| preset.value());
                let start = Reachable::only(width, &preset.unwrap_or_default());
                let reset = register.reset.map_or(Reachable::NOTHING, |reset| {
                    self.loaded(Some(reset.signal), reset.value)
                });
                let load = self.loaded(register.enable, register.next);
                start.or(&reset).or(&load)
            }
            OpKind::Constant(constant) => Reachable::only(width, &constant.value()),
            OpKind::Mux => {
                let select = self.value(operands[0]);
                let arm = |is_chosen: bool, arm: usize| match is_chosen {
                    true => self.value(operands[arm]),
                    false => Reachable::NOTHING,
                };
                arm(select.can_be_true(), 1).or(&arm(select.can_be_false(), 2))
            }
            OpKind::Extract { low_bit } => self
                .value(operands[0])
                .map(|bits| (bits >> low_bit) & ones(width)),
            OpKind::Concat => {
                let parts = operands.iter().zip(values());
                parts.fold(Reachable::NOTHING, |high, (operand, low)| {
                    high.map(|bits| bits << operand.width(self.api)).or(&low)
                })
            }
            OpKind::And => fold(values(), |a, b| Reachable {
                zero: &a.zero | &b.zero,
                one: &a.one & &b.one,
            }),
            OpKind::Or => fold(values(), |a, b| Reachable {
                zero: &a.zero & &b.zero,
                one: &a.one | &b.one,
            }),
            OpKind::Xor => fold(values(), |a, b| Reachable {
                zero: (&a.zero & &b.zero) | (&a.one & &b.one),
                one: (&a.zero & &b.one) | (&a.one & &b.zero),
            }),
            OpKind::Add | OpKind::Sub | OpKind::Mul
                if !operands.iter().all(|operand| self.has_value(*operand)) =>
            {
                Reachable::NOTHING
            }
            OpKind::Add => arithmetic(width, values(), |sum, operand| sum + operand),
            OpKind::Sub => arithmetic(width, values(), |difference, operand| {
                difference + (BigUint::from(1_u8) << width) - operand
            }),
            OpKind::Mul if values().any(|operand| operand.one == BigUint::ZERO) => {
                Reachable::only(width, &BigUint::ZERO)
            }
            OpKind::Mul => arithmetic(width, values(), |product, operand| product * operand),
            OpKind::ICmp(_) if !operands.iter().all(|operand| self.has_value(*operand)) => {
                Reachable::NOTHING
            }
            OpKind::ICmp(Predicate::Eq) => self.value(operands[0]).equals(&self.value(operands[1])),
            OpKind::ICmp(Predicate::Ne) => {
                let equal = self.value(operands[0]).equals(&self.value(operands[1]));
                Reachable::flag(equal.can_be_true(), equal.can_be_false())
            }
            _ => Reachable::anything(width),
        }
    }

    /// What a state element takes from `data` if `enable` can be high.
    fn loaded(&self, enable: Option<Value<'m>>, data: Value<'m>) -> Reachable {
        match enable.is_none_or(|enable| self.value(enable).can_be_true()) {
            true => self.value(data),
            false => Reachable::NOTHING,
        }
    }
}

fn fold(
    mut values: impl Iterator<Item = Reachable>,
    join: impl Fn(Reachable, Reachable) -> Reachable,
) -> Reachable {
    let first = values.next().expect("a bitwise op has an operand");
    values.fold(first, join)
}

/// A low bit of a sum or a product follows from the bits of the operands up to it.
fn arithmetic(
    width: u32,
    operands: impl Iterator<Item = Reachable> + Clone,
    join: impl Fn(BigUint, BigUint) -> BigUint,
) -> Reachable {
    let variable = operands.clone().map(|operand| operand.variable());
    let first_variable = variable.filter_map(|bits| bits.trailing_zeros()).min();
    let known = ones(first_variable.map_or(width, |bit| bit as u32));
    let values = operands.map(|operand| operand.one & &known);
    let value = values.reduce(join).expect("arithmetic has an operand") & &known;
    let unknown = ones(width) ^ &known;
    Reachable {
        zero: &unknown | (&known ^ &value),
        one: unknown | value,
    }
}
