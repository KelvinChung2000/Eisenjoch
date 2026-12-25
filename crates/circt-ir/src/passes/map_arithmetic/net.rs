use std::ops::Not;

use num_bigint::BigUint;

use crate::ffi::Api;
use crate::operation::Value;
use crate::rewrite::Rewriter;
use crate::view::OpKind;
use crate::wiring::Bit;

/// One bit behind all wiring and inverters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Net<'m> {
    Constant(bool),
    Signal {
        value: Value<'m>,
        index: u32,
        inverted: bool,
    },
}

impl Not for Net<'_> {
    type Output = Self;

    fn not(self) -> Self {
        self.inverted_if(true)
    }
}

impl From<bool> for Net<'_> {
    fn from(constant: bool) -> Self {
        Self::Constant(constant)
    }
}

impl<'m> Net<'m> {
    pub(super) fn inverted_if(self, invert: bool) -> Self {
        match self {
            Self::Constant(constant) => Self::Constant(constant != invert),
            Self::Signal {
                value,
                index,
                inverted,
            } => Self::Signal {
                value,
                index,
                inverted: inverted != invert,
            },
        }
    }

    pub(super) fn constant(self) -> Option<bool> {
        match self {
            Self::Constant(constant) => Some(constant),
            Self::Signal { .. } => None,
        }
    }

    /// Bit `index` of a result of an op.
    pub(super) fn output(value: Value<'m>, index: usize) -> Self {
        Self::Signal {
            value,
            index: index as u32,
            inverted: false,
        }
    }

    pub(super) fn behind(api: &'static Api, mut bit: Bit<'m>) -> Self {
        let mut inverted = false;
        loop {
            let (value, index) = match bit {
                Bit::Constant(constant) => return Self::Constant(constant != inverted),
                Bit::Signal { value, index } => (value, index),
            };
            let Some((operand, inverts)) = inverter_input(api, value, index) else {
                return Self::Signal {
                    value,
                    index,
                    inverted,
                };
            };
            bit = operand;
            inverted ^= inverts;
        }
    }

    pub(super) fn of_constant(value: &BigUint, width: usize) -> Vec<Self> {
        let bits = (0..width as u64).map(|index| Self::Constant(value.bit(index)));
        bits.collect()
    }
}

/// What a bit of an XOR with a constant complements or passes on.
fn inverter_input<'m>(api: &'static Api, value: Value<'m>, index: u32) -> Option<(Bit<'m>, bool)> {
    let operation = value.defining_operation(api)?;
    if OpKind::read(operation)? != OpKind::Xor {
        return None;
    }
    let &[left, right] = operation.operands().as_slice() else {
        return None;
    };
    let [left, right] = [left, right].map(|operand| Bit::of(api, operand, index));
    match (left.constant(), right.constant()) {
        (_, Some(inverts)) => Some((left, inverts)),
        (Some(inverts), _) => Some((right, inverts)),
        _ => None,
    }
}

/// The sum and the carry of three bits, where both are one of the bits or its complement.
/// This is so if two of the bits are equal or opposite.
pub(super) fn known_sum<'m>(bits: [Net<'m>; 3]) -> Option<[Net<'m>; 2]> {
    let [first, second, third] = bits;
    let orders = [
        [first, second, third],
        [first, third, second],
        [second, third, first],
    ];
    orders.into_iter().find_map(|[one, other, last]| {
        if one == other {
            Some([last, one])
        } else if one == !other {
            Some([!last, last])
        } else {
            None
        }
    })
}

/// The nets as one value. Neighbours that come from one word stay together.
pub(super) fn word<'m>(rewriter: &Rewriter<'m>, nets: &[Net<'m>]) -> Value<'m> {
    let mut parts = Vec::new();
    let mut rest = nets;
    while let [first, ..] = rest {
        let (part, length) = match *first {
            Net::Constant(_) => constant_part(rewriter, rest),
            Net::Signal {
                value,
                index,
                inverted,
            } => {
                let follows = |(offset, net): &(u32, &Net<'m>)| {
                    let next = Net::Signal {
                        value,
                        index: index + offset,
                        inverted,
                    };
                    **net == next
                };
                let length = (0..).zip(rest).take_while(follows).count();
                (
                    part_of(rewriter, value, index, length as u32, inverted),
                    length,
                )
            }
        };
        parts.push(part);
        rest = &rest[length..];
    }
    parts.reverse();
    match parts.as_slice() {
        [part] => *part,
        parts => rewriter.concat(parts),
    }
}

fn constant_part<'m>(rewriter: &Rewriter<'m>, nets: &[Net<'m>]) -> (Value<'m>, usize) {
    let mut bits = BigUint::ZERO;
    let constants = nets.iter().map_while(|net| net.constant());
    let mut length = 0;
    for constant in constants {
        bits.set_bit(length, constant);
        length += 1;
    }
    (rewriter.constant(length as u32, &bits), length as usize)
}

fn part_of<'m>(
    rewriter: &Rewriter<'m>,
    value: Value<'m>,
    index: u32,
    length: u32,
    inverted: bool,
) -> Value<'m> {
    let part = match length {
        1 => rewriter.bit(value, index),
        _ if length == value.width(rewriter.api()) => value,
        _ => rewriter.extract(value, index, length),
    };
    match inverted {
        true => rewriter.not(part),
        false => part,
    }
}
