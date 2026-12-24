use std::collections::HashMap;
use std::hash::Hash;
use std::sync::Arc;

use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure};
use crate::rewrite::rewrite_module;
use crate::target::TargetCosts;
use crate::view::{Constant, HwModule, OpKind, ResetKind, Type};

/// Assumes that all registers with one preset are equal, and separates them
/// until no two that are still together have different inputs. This also finds
/// equal registers that feed themselves, as each one with an enable does.
#[derive(Clone)]
pub(super) struct MergeRegisters;

impl Pass for MergeRegisters {
    type Unit<'m> = HwModule<'m>;

    const NAME: &'static str = "merge-registers";
    const SUMMARY: &'static str = "Merge registers that always hold the same value";

    fn new(_: Arc<dyn TargetCosts>) -> Self {
        Self
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), PassFailure> {
        let mut kept = HashMap::new();
        let mut duplicates = Vec::new();
        for (register, class) in register_classes(module) {
            let original = *kept.entry(class).or_insert(register);
            if original != register {
                duplicates.push((register, original.results()[0]));
            }
        }
        rewrite_module(module, |rewriter| {
            for (register, original) in duplicates {
                unsafe { rewriter.replace(register, original) };
            }
        });
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Class(usize);

/// What two results have in common if they are equal for equal operands.
#[derive(PartialEq, Eq, Hash)]
enum Function<'m> {
    Register {
        ty: Type,
        reset: Option<ResetKind>,
        enable: bool,
        preset: Option<Constant>,
    },
    Logic {
        kind: OpKind<'m>,
        ty: Type,
    },
    /// Equal to nothing but itself.
    Opaque(Value<'m>),
}

impl<'m> Function<'m> {
    fn of(operation: Operation<'m>, result: Value<'m>) -> Self {
        let ty = Type::of(operation.api, result);
        match (OpKind::read(operation), ty) {
            (Some(OpKind::Register(register)), Some(ty)) => Self::Register {
                ty,
                reset: register.reset.map(|reset| reset.kind),
                enable: register.enable.is_some(),
                preset: register.preset,
            },
            (Some(kind), Some(ty)) if is_logic(&kind) => Self::Logic { kind, ty },
            _ => Self::Opaque(result),
        }
    }

    fn is_commutative(&self) -> bool {
        use OpKind::{Add, And, Mul, Or, Xor};
        matches!(
            self,
            Self::Logic {
                kind: Add | And | Mul | Or | Xor,
                ..
            }
        )
    }
}

fn is_logic(kind: &OpKind<'_>) -> bool {
    !matches!(
        kind,
        OpKind::Instance { .. }
            | OpKind::Output
            | OpKind::Wire { .. }
            | OpKind::StructExplode
            | OpKind::Register(_)
            | OpKind::Memory(_)
            | OpKind::MemoryRead(_)
            | OpKind::MemoryWrite(_)
            | OpKind::MemoryReadWrite(_)
            | OpKind::ClockGate { .. }
            | OpKind::ClockMux
            | OpKind::ClockDivider { .. }
    )
}

fn register_classes(module: HwModule<'_>) -> Vec<(Operation<'_>, Class)> {
    let operation = module.operation();
    let api = operation.api;
    let mut functions = HashMap::new();
    let mut order = Vec::new();
    for operation in operation.body() {
        for operand in operation.operands() {
            if operand.defining_operation(api).is_none()
                && functions
                    .insert(operand, Function::Opaque(operand))
                    .is_none()
            {
                order.push(operand);
            }
        }
        for result in operation.results() {
            functions.insert(result, Function::of(operation, result));
            order.push(result);
        }
    }
    let index: HashMap<_, _> = (0..).zip(&order).map(|(at, value)| (*value, at)).collect();
    let operands: Vec<Vec<usize>> = order
        .iter()
        .map(|value| {
            let operands = value.defining_operation(api).map(Operation::operands);
            let operands = operands.into_iter().flatten();
            operands.map(|operand| index[&operand]).collect()
        })
        .collect();

    let mut classes = number(order.iter().map(|value| &functions[value]));
    loop {
        let refined = number((0..order.len()).map(|at| {
            let operands = operands[at].iter().map(|operand| classes[*operand]);
            let mut operands: Vec<_> = operands.collect();
            if functions[&order[at]].is_commutative() {
                operands.sort_unstable();
            }
            (classes[at], operands)
        }));
        if refined == classes {
            break;
        }
        classes = refined;
    }
    order
        .into_iter()
        .zip(classes)
        .filter_map(|(value, class)| Some((value.defining_operation(api)?, class)))
        .filter(|(operation, _)| matches!(OpKind::read(*operation), Some(OpKind::Register(_))))
        .collect()
}

/// Gives equal keys the same class, in the order in which they first occur.
fn number<K: Eq + Hash>(keys: impl Iterator<Item = K>) -> Vec<Class> {
    let mut classes = HashMap::new();
    keys.map(|key| {
        let next = Class(classes.len());
        *classes.entry(key).or_insert(next)
    })
    .collect()
}
