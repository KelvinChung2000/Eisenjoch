use std::collections::HashSet;

use num_bigint::BigUint;

use crate::demanded_bits::DemandedBits;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::view::{HwModule, OpKind, Type};

/// Removes the registers, latches, memories and generic cells that no output and no
/// other instance depends on. A register that only holds itself has a use, so
/// canonicalisation keeps it.
#[derive(Clone)]
pub(super) struct RemoveUnusedState;

impl Pass for RemoveUnusedState {
    type Unit<'m> = HwModule<'m>;

    const NAME: &'static str = "remove-unused-state";
    const SUMMARY: &'static str =
        "Remove registers, latches, memories and generic cells that no output depends on";

    fn new(_: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self)
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), PassFailure> {
        let used = used_values(module);
        let operations: Vec<_> = module.operation().body().collect();
        let is_unused = |operation: Operation<'_>| {
            let mut results = operation.results().into_iter();
            results.all(|result| !used.contains(&result))
        };
        rewrite_module(module, |rewriter| {
            let mut memories = Vec::new();
            for operation in operations {
                match OpKind::read(operation) {
                    Some(OpKind::Memory(_)) if is_unused(operation) => memories.push(operation),
                    Some(OpKind::Register(_) | OpKind::MemoryRead(_)) if is_unused(operation) => {
                        replace_with_zero(rewriter, operation);
                    }
                    Some(OpKind::Instance { module, .. })
                        if is_generic(module) && is_unused(operation) =>
                    {
                        replace_with_zero(rewriter, operation);
                    }
                    Some(OpKind::MemoryReadWrite(port)) if !used.contains(&port.memory) => {
                        replace_with_zero(rewriter, operation);
                    }
                    _ => {}
                }
            }
            for memory in memories {
                let writes: Vec<_> = memory.results()[0].users(rewriter.api()).collect();
                for write in writes {
                    unsafe { rewriter.erase(write) };
                }
                unsafe { rewriter.erase(memory) };
            }
        });
        Ok(())
    }
}

/// Whether the cell is a latch or one that the passes make. Another instance can do more
/// than drive its outputs.
fn is_generic(module: &str) -> bool {
    module.starts_with('$') || module.starts_with(HwModule::LATCH)
}

fn replace_with_zero<'m>(rewriter: &mut Rewriter<'m>, operation: Operation<'m>) {
    rewriter.insert_before(operation, operation);
    let results = operation.results().into_iter();
    let zeros = results.map(|result| {
        let ty = Type::of(rewriter.api(), result).expect("a checked module has typed values only");
        let zero = rewriter.constant(ty.width() as u32, &BigUint::ZERO);
        match ty {
            Type::Integer { .. } => zero,
            _ => rewriter.bitcast(zero, result),
        }
    });
    let zeros: Vec<_> = zeros.collect();
    unsafe { rewriter.replace_results(operation, &zeros) };
}

/// The values with a bit that an output or an instance of no generic cell depends on. A
/// write counts as a part of its memory.
fn used_values(module: HwModule<'_>) -> HashSet<Value<'_>> {
    let api = module.operation().api;
    let demanded = DemandedBits::of(module);
    let has_no_reader = |value| {
        matches!(Type::of(api, value), Some(Type::Integer { .. })) && demanded.width(value) == 0
    };
    let mut used = HashSet::new();
    let mut pending: Vec<Value<'_>> = Vec::new();
    for operation in module.operation().body() {
        let is_observed = match OpKind::read(operation) {
            None | Some(OpKind::Output) => true,
            Some(OpKind::Instance { module, .. }) => !is_generic(module),
            _ => false,
        };
        if is_observed {
            pending.extend(operation.operands());
        }
    }
    while let Some(value) = pending.pop() {
        if has_no_reader(value) || !used.insert(value) {
            continue;
        }
        let Some(operation) = value.defining_operation(api) else {
            continue;
        };
        pending.extend(operation.operands());
        if matches!(OpKind::read(operation), Some(OpKind::Memory(_))) {
            for port in value.users(api) {
                if !matches!(OpKind::read(port), Some(OpKind::MemoryRead(_))) {
                    pending.extend(port.operands());
                }
            }
        }
    }
    used
}
