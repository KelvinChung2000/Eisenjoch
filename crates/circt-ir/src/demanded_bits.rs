use std::collections::HashMap;

use num_bigint::BigUint;

use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::view::{HwModule, Latch, OpKind, Type};

/// The bits of each integer that an output, a cell or a memory of the module depends on.
pub(crate) struct DemandedBits<'m> {
    masks: HashMap<Value<'m>, BigUint>,
}

impl<'m> DemandedBits<'m> {
    pub(crate) fn of(module: HwModule<'m>) -> Self {
        let mut demanded = Self {
            masks: HashMap::new(),
        };
        let mut pending = Vec::new();
        for operation in module.operation().body() {
            if operation.results().is_empty() || !is_transparent(operation) {
                for operand in operation.operands() {
                    demanded.add(
                        operation,
                        operand,
                        every_bit(operation, operand),
                        &mut pending,
                    );
                }
            }
        }
        while let Some(value) = pending.pop() {
            let Some(operation) = value.defining_operation(module.operation().api) else {
                continue;
            };
            if is_transparent(operation) {
                let mask = demanded.masks[&value].clone();
                for (operand, mask) in operand_masks(operation, &mask) {
                    demanded.add(operation, operand, mask, &mut pending);
                }
            }
        }
        demanded
    }

    fn add(
        &mut self,
        reader: Operation<'m>,
        value: Value<'m>,
        mask: BigUint,
        pending: &mut Vec<Value<'m>>,
    ) {
        if !matches!(Type::of(reader.api, value), Some(Type::Integer { .. })) {
            return;
        }
        let known = self.masks.entry(value).or_default();
        let joined = &*known | mask;
        if joined != *known {
            *known = joined;
            pending.push(value);
        }
    }

    pub(crate) fn mask(&self, value: Value<'m>) -> BigUint {
        self.masks.get(&value).cloned().unwrap_or_default()
    }

    /// The width of `value` without the leading bits that nothing depends on.
    pub(crate) fn width(&self, value: Value<'m>) -> u32 {
        self.masks.get(&value).map_or(0, |mask| mask.bits() as u32)
    }
}

/// Whether the demand on the result of an op tells the demand on its operands. A value
/// that is not an integer has all bits in demand.
fn is_transparent(operation: Operation<'_>) -> bool {
    let is_integer =
        |value: &Value<'_>| matches!(Type::of(operation.api, *value), Some(Type::Integer { .. }));
    let is_logic_or_state = || {
        !matches!(
            OpKind::read(operation),
            None | Some(
                OpKind::Instance { .. }
                    | OpKind::MemoryRead(_)
                    | OpKind::MemoryWrite(_)
                    | OpKind::MemoryReadWrite(_)
                    | OpKind::Output
            )
        )
    };
    let has_integers = operation.results().iter().all(is_integer);
    has_integers && (Latch::read(operation).is_some() || is_logic_or_state())
}

fn ones(width: u32) -> BigUint {
    (BigUint::from(1_u8) << width) - 1_u8
}

fn every_bit<'m>(operation: Operation<'m>, value: Value<'m>) -> BigUint {
    match Type::of(operation.api, value) {
        Some(Type::Integer { width }) => ones(width),
        _ => BigUint::ZERO,
    }
}

/// The bits of `value` that a constant, or a constant part of a word, holds at `level`.
fn constant_bits(api: &'static Api, value: Value<'_>, level: bool) -> BigUint {
    let Some(operation) = value.defining_operation(api) else {
        return BigUint::ZERO;
    };
    match OpKind::read(operation) {
        Some(OpKind::Constant(constant)) if level => constant.value(),
        Some(OpKind::Constant(constant)) => ones(constant.width) ^ constant.value(),
        Some(OpKind::Concat) => operation
            .operands()
            .iter()
            .fold(BigUint::ZERO, |high, part| {
                (high << part.width(api)) | constant_bits(api, *part, level)
            }),
        _ => BigUint::ZERO,
    }
}

fn operand_masks<'m>(operation: Operation<'m>, mask: &BigUint) -> Vec<(Value<'m>, BigUint)> {
    let api = operation.api;
    let operands = operation.operands();
    let up_to_highest = || ones(mask.bits() as u32);
    let bitwise = |decided_by: bool| {
        let of_operand = |operand: &Value<'m>| {
            let others = operands.iter().filter(|other| *other != operand);
            let undecided = others.fold(mask.clone(), |mask, other| {
                let decided = constant_bits(api, *other, decided_by);
                &mask ^ (&mask & decided)
            });
            (*operand, undecided)
        };
        operands.iter().map(of_operand).collect()
    };
    let each = |mask: &mut dyn FnMut(Value<'m>) -> BigUint| {
        let operands = operands.iter();
        operands.map(|operand| (*operand, mask(*operand))).collect()
    };
    let width = operation.results()[0].width(api);
    if let Some(latch) = Latch::read(operation) {
        return vec![(latch.enable, ones(1)), (latch.data, mask.clone())];
    }
    match OpKind::read(operation) {
        Some(OpKind::And) => bitwise(false),
        Some(OpKind::Or) => bitwise(true),
        Some(OpKind::Xor | OpKind::AndInverter(_) | OpKind::Wire { .. }) => {
            each(&mut |_| mask.clone())
        }
        Some(OpKind::Mux) => vec![
            (operands[0], ones(1)),
            (operands[1], mask.clone()),
            (operands[2], mask.clone()),
        ],
        Some(OpKind::Add | OpKind::Sub | OpKind::Mul) => each(&mut |_| up_to_highest()),
        Some(OpKind::Extract { low_bit }) => vec![(operands[0], mask << low_bit)],
        Some(OpKind::Concat) => {
            let mut low_bit = width;
            each(&mut |operand| {
                low_bit -= operand.width(api);
                (mask >> low_bit) & ones(operand.width(api))
            })
        }
        Some(OpKind::Register(register)) => {
            let mut masks = vec![(register.next, mask.clone())];
            masks.extend(register.enable.map(|enable| (enable, ones(1))));
            if let Some(reset) = register.reset {
                masks.extend([(reset.signal, ones(1)), (reset.value, mask.clone())]);
            }
            masks
        }
        _ => each(&mut |operand| every_bit(operation, operand)),
    }
}
