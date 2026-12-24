use std::collections::HashSet;
use std::sync::Arc;

use num_bigint::BigUint;

use crate::known_bits::constant;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure};
use crate::rewrite::{rewrite_greedily, Replacement, RewritePattern, Rewriter, Root};
use crate::target::TargetCosts;
use crate::view::{HwModule, OpKind, Register};

/// A register without a preset folds only to zero, which is what a device and a
/// two-state simulator start it with.
#[derive(Clone)]
pub(super) struct ConstantRegisters;

impl Pass for ConstantRegisters {
    type Unit<'m> = HwModule<'m>;

    const NAME: &'static str = "constant-registers";
    const SUMMARY: &'static str = "Replace registers that only ever load one constant";

    fn new(_: Arc<dyn TargetCosts>) -> Self {
        Self
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), PassFailure> {
        rewrite_greedily(module, &[&ConstantRegister])
    }
}

struct ConstantRegister;

impl RewritePattern for ConstantRegister {
    fn roots(&self) -> &'static [Root] {
        &[Root::Register]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Option<Vec<Replacement<'m>>> {
        let Some(OpKind::Register(register)) = OpKind::read(root) else {
            return None;
        };
        let held = root.results()[0];
        let value = only_constant(root, &register, held)?;
        Some(vec![Replacement {
            operation: root,
            value: rewriter.constant(held.width(root.api), &value),
        }])
    }
}

/// The one constant that the register loads, resets to and starts with. It may
/// also hold its value.
fn only_constant<'m>(
    operation: Operation<'m>,
    register: &Register<'m>,
    held: Value<'m>,
) -> Option<BigUint> {
    let api = operation.api;
    let mut constants: HashSet<BigUint> = register
        .preset
        .iter()
        .map(|preset| preset.value())
        .collect();
    let mut seen = HashSet::from([held]);
    let mut pending = vec![register.next];
    pending.extend(register.reset.map(|reset| reset.value));
    while let Some(value) = pending.pop() {
        if !seen.insert(value) {
            continue;
        }
        if let Some(constant) = constant(api, value) {
            constants.insert(constant);
        } else {
            let mux = value.defining_operation(api)?;
            if OpKind::read(mux) != Some(OpKind::Mux) {
                return None;
            }
            pending.extend(&mux.operands()[1..]);
        }
        if constants.len() > 1 {
            return None;
        }
    }
    constants
        .into_iter()
        .next()
        .filter(|value| register.preset.is_some() || *value == BigUint::ZERO)
}
