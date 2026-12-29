use num_bigint::BigUint;

use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::target::Extent;
use crate::view::OpKind;

const MAX_DEPTH: u32 = 6;

pub(crate) fn constant(api: &'static Api, value: Value<'_>) -> Option<BigUint> {
    match OpKind::read(value.defining_operation(api)?)? {
        OpKind::Constant(constant) => Some(constant.value()),
        _ => None,
    }
}

/// The width of `value` without the leading bits that are known to be zero.
pub(crate) fn active_width(api: &'static Api, value: Value<'_>) -> u32 {
    active_width_within(api, value, MAX_DEPTH)
}

pub(crate) fn extent(api: &'static Api, value: Value<'_>) -> Extent {
    extent_within(api, value, MAX_DEPTH)
}

/// The shortest extent of a constant in a word of `width` bits.
pub(crate) fn constant_extent(value: &BigUint, width: u32) -> Extent {
    let unsigned = Extent::unsigned(value.bits() as u32);
    let complement = (BigUint::from(1_u8) << width) - 1_u8 - value;
    let signed = Extent::signed(complement.bits() as u32 + 1);
    if signed.width < unsigned.width {
        signed
    } else {
        unsigned
    }
}

fn active_width_within(api: &'static Api, value: Value<'_>, depth: u32) -> u32 {
    let extent = extent_within(api, value, depth);
    if extent.signed {
        value.width(api)
    } else {
        extent.width
    }
}

fn extent_within(api: &'static Api, value: Value<'_>, depth: u32) -> Extent {
    let width = value.width(api);
    let full = Extent::unsigned(width);
    let Some(operation) = value.defining_operation(api).filter(|_| depth > 0) else {
        return full;
    };
    let operands = || operation.operands().into_iter();
    let extents = || operands().map(|operand| extent_within(api, operand, depth - 1));
    let extent = match OpKind::read(operation) {
        Some(OpKind::Constant(constant)) => constant_extent(&constant.value(), width),
        Some(OpKind::Concat) => sign_extended(api, operation).unwrap_or_else(|| {
            let mut below = width;
            for operand in operands() {
                below -= operand.width(api);
                let active = active_width_within(api, operand, depth - 1);
                if active > 0 {
                    return Extent::unsigned(below + active);
                }
            }
            Extent::unsigned(0)
        }),
        Some(OpKind::Add) => {
            let widest = extents().reduce(Extent::including).unwrap_or(full);
            widest.with_carries(operands().len())
        }
        Some(OpKind::Sub) => {
            let widest = extents().reduce(Extent::including).unwrap_or(full);
            Extent::signed(widest.width + 1)
        }
        _ => full,
    };
    if extent.width < width {
        extent
    } else {
        full
    }
}

/// The extent of a value whose leading bits all repeat one bit.
fn sign_extended(api: &'static Api, concat: Operation<'_>) -> Option<Extent> {
    let operands = concat.operands();
    let (padding, rest) = operands.split_first()?;
    let below = rest.iter().map(|value| value.width(api)).sum();
    if repeats_top_bit(api, *padding, *rest.first()?) {
        return Some(Extent::signed(below));
    }
    let is_sign = padding.width(api) > 1 && repeated_bit(api, *padding).is_some();
    is_sign.then(|| Extent::signed(below + 1))
}

pub(crate) fn repeats_top_bit(api: &'static Api, padding: Value<'_>, value: Value<'_>) -> bool {
    repeated_bit(api, padding)
        .is_some_and(|bit| bit_source(api, bit, 0) == bit_source(api, value, value.width(api) - 1))
}

fn repeated_bit<'m>(api: &'static Api, padding: Value<'m>) -> Option<Value<'m>> {
    let source = padding.defining_operation(api);
    let bit = match source.and_then(|source| Some((source, OpKind::read(source)?))) {
        Some((source, OpKind::Replicate)) => source.operands()[0],
        _ => padding,
    };
    (bit.width(api) == 1).then_some(bit)
}

fn bit_source<'m>(api: &'static Api, value: Value<'m>, index: u32) -> (Value<'m>, u32) {
    let Some(operation) = value.defining_operation(api) else {
        return (value, index);
    };
    match OpKind::read(operation) {
        Some(OpKind::Extract { low_bit }) => {
            bit_source(api, operation.operands()[0], low_bit + index)
        }
        _ => (value, index),
    }
}
