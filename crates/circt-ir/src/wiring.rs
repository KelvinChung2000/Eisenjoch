use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::view::{ClockLevel, OpKind, Type};

/// One bit behind all wiring, which is the ops that only move bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Bit<'m> {
    Constant(bool),
    Signal { value: Value<'m>, index: u32 },
}

impl<'m> Bit<'m> {
    /// Whether an op only moves bits, so that [`Self::of`] looks through it.
    pub(crate) fn is_wiring(operation: Operation<'m>) -> bool {
        let [value] = operation.results()[..] else {
            return false;
        };
        Self::of(operation.api, value, 0) != Self::Signal { value, index: 0 }
    }

    /// Follows the wiring back from bit `index` of `value`.
    pub(crate) fn of(api: &'static Api, mut value: Value<'m>, mut index: u32) -> Self {
        loop {
            let signal = Self::Signal { value, index };
            let Some(operation) = value.defining_operation(api) else {
                return signal;
            };
            let kind = OpKind::read(operation);
            let operands = operation.operands();
            (value, index) = match kind {
                Some(OpKind::Constant(constant)) => {
                    return Self::Constant(constant.value().bit(index.into()));
                }
                Some(OpKind::ConstantClock(level)) => {
                    return Self::Constant(level == ClockLevel::High);
                }
                Some(
                    OpKind::Wire { .. } | OpKind::Bitcast | OpKind::ToClock | OpKind::FromClock,
                ) => (operands[0], index),
                Some(OpKind::Extract { low_bit }) => (operands[0], low_bit + index),
                Some(OpKind::Replicate) => (operands[0], index % operands[0].width(api)),
                Some(OpKind::Reverse) => (operands[0], value.width(api) - 1 - index),
                Some(OpKind::Concat) => concatenated(api, &operands, index),
                _ => return signal,
            };
        }
    }

    /// The bits of `value`, the least significant one first.
    pub(crate) fn all(api: &'static Api, value: Value<'m>) -> impl Iterator<Item = Self> {
        let ty = Type::of(api, value).expect("a checked module has typed values only");
        (0..ty.width() as u32).map(move |index| Self::of(api, value, index))
    }

    pub(crate) fn constant(self) -> Option<bool> {
        match self {
            Self::Constant(constant) => Some(constant),
            Self::Signal { .. } => None,
        }
    }
}

/// The condition that a net has the level `active`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Literal<'m> {
    pub(crate) bit: Bit<'m>,
    pub(crate) active: bool,
}

impl<'m> Literal<'m> {
    /// Looks through the inverters in front of `bit`.
    pub(crate) fn of(api: &'static Api, mut bit: Bit<'m>, mut active: bool) -> Self {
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

    pub(crate) fn negated(self) -> Self {
        Self {
            active: !self.active,
            ..self
        }
    }
}

fn concatenated<'m>(api: &'static Api, operands: &[Value<'m>], mut index: u32) -> (Value<'m>, u32) {
    for operand in operands.iter().rev() {
        let width = operand.width(api);
        if index < width {
            return (*operand, index);
        }
        index -= width;
    }
    unreachable!("a verified concat is as wide as its operands")
}
