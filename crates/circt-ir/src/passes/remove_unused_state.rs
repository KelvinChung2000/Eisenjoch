use std::collections::HashSet;

use num_bigint::BigUint;

use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::view::{HwModule, OpKind, Type};

/// Removes the registers and memories that no output and no instance depends on. A
/// register that only holds itself has a use, so canonicalisation keeps it.
#[derive(Clone)]
pub(super) struct RemoveUnusedState;

impl Pass for RemoveUnusedState {
    type Unit<'m> = HwModule<'m>;

    const NAME: &'static str = "remove-unused-state";
    const SUMMARY: &'static str = "Remove registers and memories that no output depends on";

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

fn replace_with_zero<'m>(rewriter: &mut Rewriter<'m>, operation: Operation<'m>) {
    let result = operation.results()[0];
    let ty = Type::of(rewriter.api(), result).expect("a checked module has typed values only");
    rewriter.insert_before(operation, operation);
    let zero = rewriter.constant(ty.width() as u32, &BigUint::ZERO);
    let zero = match ty {
        Type::Integer { .. } => zero,
        _ => rewriter.bitcast(zero, result),
    };
    unsafe { rewriter.replace(operation, zero) };
}

/// The values that an output or an instance depends on. A write counts as a part of
/// its memory.
fn used_values(module: HwModule<'_>) -> HashSet<Value<'_>> {
    let api = module.operation().api;
    let mut used = HashSet::new();
    let mut pending: Vec<Value<'_>> = Vec::new();
    for operation in module.operation().body() {
        if matches!(
            OpKind::read(operation),
            None | Some(OpKind::Output | OpKind::Instance { .. })
        ) {
            pending.extend(operation.operands());
        }
    }
    while let Some(value) = pending.pop() {
        if !used.insert(value) {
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
