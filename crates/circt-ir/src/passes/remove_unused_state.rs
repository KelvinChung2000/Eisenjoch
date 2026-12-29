use std::collections::HashSet;

use num_bigint::BigUint;

use super::narrow_state::{states, Narrowing};
use crate::cell::Declarations;
use crate::demanded_bits::DemandedBits;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::view::{Design, HwModule, Latch, OpKind, Type};

/// Removes the bits of registers and latches, the memories and the generic cells that no
/// output and no other instance depends on. A register that only holds itself has a use, so
/// canonicalisation keeps it.
#[derive(Clone)]
pub(super) struct RemoveUnusedState;

impl Pass for RemoveUnusedState {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "remove-unused-state";
    const SUMMARY: &'static str =
        "Remove register and latch bits, memories and generic cells that no output depends on";

    fn new(_: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self)
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let mut declarations = Declarations::of(&design);
        for module in design.modules() {
            remove_unused_state(module, &mut declarations);
        }
        Ok(())
    }
}

fn remove_unused_state<'m>(module: HwModule<'m>, declarations: &mut Declarations<'m>) {
    let demanded = DemandedBits::of(module);
    let used = used_values(module, &demanded);
    let is_unused = |operation: Operation<'_>| {
        let mut results = operation.results().into_iter();
        results.all(|result| !used.contains(&result))
    };
    let narrowings = states(module).filter_map(|state| {
        let read = match is_unused(state) {
            true => BigUint::ZERO,
            false => demanded.mask(state.results()[0]),
        };
        Narrowing::new(state, &read, &BigUint::ZERO)
    });
    let narrowings: Vec<_> = narrowings.collect();
    let operations: Vec<_> = module.operation().body().collect();
    rewrite_module(module, |rewriter| {
        let mut memories = Vec::new();
        for operation in operations {
            match OpKind::read(operation) {
                Some(OpKind::Memory(_)) if is_unused(operation) => memories.push(operation),
                Some(OpKind::MemoryRead(_)) if is_unused(operation) => {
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
        for narrowing in narrowings {
            narrowing.apply(rewriter, declarations);
        }
    });
}

/// Whether the passes make the cell. Another instance can do more than drive its outputs.
fn is_generic(module: &str) -> bool {
    module.starts_with('$')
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
fn used_values<'m>(module: HwModule<'m>, demanded: &DemandedBits<'m>) -> HashSet<Value<'m>> {
    let api = module.operation().api;
    let has_no_reader = |value| {
        matches!(Type::of(api, value), Some(Type::Integer { .. })) && demanded.width(value) == 0
    };
    let mut used = HashSet::new();
    let mut pending: Vec<Value<'m>> = Vec::new();
    for operation in module.operation().body() {
        let is_observed = match OpKind::read(operation) {
            None | Some(OpKind::Output) => true,
            Some(OpKind::Instance { module, .. }) => {
                !is_generic(module) && Latch::read(operation).is_none()
            }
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
