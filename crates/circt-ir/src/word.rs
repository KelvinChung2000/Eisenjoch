use num_bigint::BigUint;

use crate::ffi::Api;
use crate::known_bits::{constant, extent, repeats_top_bit};
use crate::operation::{Operation, Value};
use crate::rewrite::Rewriter;
use crate::target::Extent;
use crate::view::OpKind;
use crate::wiring::Bit;

/// A value in a word of `width` bits. The bits above the value are zero, or copies
/// of its top bit if it is signed. A value that fills the word counts as signed.
#[derive(Clone, Copy)]
pub(crate) struct Word<'m> {
    pub(crate) value: Value<'m>,
    signed: bool,
    width: u32,
    /// The whole word, if the IR has it.
    padded: Option<Value<'m>>,
}

impl PartialEq for Word<'_> {
    fn eq(&self, other: &Self) -> bool {
        (self.value, self.signed, self.width) == (other.value, other.signed, other.width)
    }
}

impl Eq for Word<'_> {}

impl<'m> Word<'m> {
    /// Reads a value without its padding.
    pub(crate) fn of(api: &'static Api, value: Value<'m>) -> Self {
        Self::whole(api, value).without_padding(api)
    }

    /// The result of an op, with all of its bits.
    pub(crate) fn whole(api: &'static Api, value: Value<'m>) -> Self {
        Self {
            value,
            signed: true,
            width: value.width(api),
            padded: Some(value),
        }
    }

    fn without_padding(self, api: &'static Api) -> Self {
        match padded(api, self.value) {
            Some((value, signed)) if self.signed || !signed => Self {
                value,
                signed,
                ..self
            }
            .without_padding(api),
            _ => self,
        }
    }

    /// The op that makes the value, and its operands in the same word. Returns
    /// `None` if the op loses bits that it would keep in the wider word.
    pub(crate) fn operands(self, api: &'static Api) -> Option<(Operation<'m>, Vec<Self>)> {
        let operation = self.value.defining_operation(api)?;
        let kind = OpKind::read(operation)?;
        if !matches!(kind, OpKind::Add | OpKind::Sub | OpKind::Mul | OpKind::Shl) {
            return None;
        }
        let word = |value: Value<'m>| Self {
            value,
            padded: (value.width(api) == self.width).then_some(value),
            ..self
        };
        let operands: Vec<_> = operation.operands().into_iter().map(word).collect();
        if self.is_padded(api) {
            let extents = operands.iter().map(|operand| operand.extent(api));
            let result = untruncated(&kind, &extents.collect::<Vec<_>>())?;
            let sign_bit = u32::from(self.signed && !result.signed);
            if result.signed && !self.signed || result.width + sign_bit > self.value.width(api) {
                return None;
            }
        }
        let operands = operands.into_iter();
        let operands = operands.map(|operand| operand.without_padding(api));
        Some((operation, operands.collect()))
    }

    pub(crate) fn width(self) -> u32 {
        self.width
    }

    /// The bits of the whole word, the least significant one first.
    pub(crate) fn bits(self, api: &'static Api) -> Vec<Bit<'m>> {
        let mut bits: Vec<_> = Bit::all(api, self.value).collect();
        let padding = match self.signed {
            true => bits.last().copied().unwrap_or(Bit::Constant(false)),
            false => Bit::Constant(false),
        };
        bits.resize(self.width as usize, padding);
        bits
    }

    fn is_padded(self, api: &'static Api) -> bool {
        self.value.width(api) < self.width
    }

    pub(crate) fn extent(self, api: &'static Api) -> Extent {
        let width = self.value.width(api);
        let extent = extent(api, self.value);
        let extent = match (self.signed, extent.signed) {
            (false, true) => Extent::unsigned(width),
            (true, false) if extent.width >= width => Extent::signed(width),
            _ => extent,
        };
        extent.within(self.width)
    }

    pub(crate) fn constant(self, api: &'static Api) -> Option<BigUint> {
        let value = constant(api, self.value)?;
        let width = self.value.width(api);
        let is_negative = self.signed && value.bits() == u64::from(width);
        let one = BigUint::from(1_u8);
        let padding = match is_negative {
            true => (one.clone() << self.width) - (one << width),
            false => BigUint::ZERO,
        };
        Some(value + padding)
    }

    /// Whether both words always hold the same number.
    pub(crate) fn equals(self, api: &'static Api, other: Self) -> bool {
        self == other
            || self
                .constant(api)
                .is_some_and(|value| other.constant(api) == Some(value))
    }

    /// Whether only one operand reads the value or its padded form.
    pub(crate) fn has_one_reader(self, api: &'static Api) -> bool {
        readers(api, self.value) == 1
    }

    pub(crate) fn build(self, rewriter: &Rewriter<'m>) -> Value<'m> {
        self.padded
            .unwrap_or_else(|| match self.constant(rewriter.api()) {
                Some(value) => rewriter.constant(self.width, &value),
                None => rewriter.resize(self.value, self.width, self.signed),
            })
    }
}

/// The extent of the result before the op cuts it to its word.
fn untruncated(kind: &OpKind<'_>, operands: &[Extent]) -> Option<Extent> {
    let widest = operands.iter().copied().reduce(Extent::including)?;
    Some(match kind {
        OpKind::Add => widest.with_carries(operands.len()),
        OpKind::Sub => Extent::signed(widest.with_carries(2).width),
        OpKind::Mul => operands.iter().copied().reduce(Extent::times)?,
        OpKind::Shl => {
            let &[value, amount] = operands else {
                unreachable!("a verified shift has two operands")
            };
            let choices = 1_u32.checked_shl(amount.width).filter(|_| !amount.signed)?;
            Extent {
                width: value.width.checked_add(choices - 1)?,
                ..value
            }
        }
        _ => return None,
    })
}

/// The lower part of a value whose upper part is zero or repeats the top bit of
/// the lower part, and whether it repeats that.
fn padded<'m>(api: &'static Api, value: Value<'m>) -> Option<(Value<'m>, bool)> {
    let concat = value.defining_operation(api)?;
    if OpKind::read(concat)? != OpKind::Concat {
        return None;
    }
    let &[padding, lower] = concat.operands().as_slice() else {
        return None;
    };
    if constant(api, padding).is_some_and(|padding| padding == BigUint::ZERO) {
        Some((lower, false))
    } else {
        repeats_top_bit(api, padding, lower).then_some((lower, true))
    }
}

fn readers(api: &'static Api, value: Value<'_>) -> usize {
    let users = value.users(api).map(|user| {
        if pads(api, user, value) {
            readers(api, user.results()[0])
        } else {
            usize::from(!only_makes_padding(api, user, value))
        }
    });
    users.sum()
}

fn pads<'m>(api: &'static Api, user: Operation<'m>, value: Value<'m>) -> bool {
    let result = user.results().first().copied();
    let source = result.and_then(|result| padded(api, result));
    source.is_some_and(|(source, _)| source == value)
}

fn only_makes_padding<'m>(api: &'static Api, user: Operation<'m>, value: Value<'m>) -> bool {
    matches!(
        OpKind::read(user),
        Some(OpKind::Extract { .. } | OpKind::Replicate)
    ) && user.results()[0]
        .users(api)
        .all(|next| pads(api, next, value) || only_makes_padding(api, next, value))
}
