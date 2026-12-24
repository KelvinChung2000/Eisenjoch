use num_bigint::BigUint;

use crate::ffi::Api;
use crate::operation::Value;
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

fn active_width_within(api: &'static Api, value: Value<'_>, depth: u32) -> u32 {
    let width = value.width(api);
    let Some(operation) = value.defining_operation(api).filter(|_| depth > 0) else {
        return width;
    };
    let active = |operand: &Value<'_>| active_width_within(api, *operand, depth - 1);
    match OpKind::read(operation) {
        Some(OpKind::Constant(constant)) => constant.value().bits() as u32,
        Some(OpKind::Concat) => {
            let mut below = width;
            for operand in operation.operands() {
                below -= operand.width(api);
                let active = active(&operand);
                if active > 0 {
                    return below + active;
                }
            }
            0
        }
        Some(OpKind::Add) => {
            let operands = operation.operands();
            let widest = operands.iter().map(active).max().unwrap_or(0);
            let carries = operands.len().next_power_of_two().trailing_zeros();
            width.min(widest + carries)
        }
        _ => width,
    }
}
