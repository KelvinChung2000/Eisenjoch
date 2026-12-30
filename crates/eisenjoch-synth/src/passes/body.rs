use std::collections::HashMap;

use crate::cell::Declarations;
use crate::context::OwnedModule;
use crate::operation::{Operation, Value};
use crate::rewrite::Rewriter;
use crate::view::{Direction, HwModule, OpKind, Register};

/// The ops of an elaborated module that take the place of a cell. Its instances refer to
/// declarations of the design.
pub(super) struct Body<'r> {
    operations: Vec<(Operation<'r>, Option<String>)>,
    inputs: Vec<Value<'r>>,
    outputs: Vec<Value<'r>>,
}

impl<'r> Body<'r> {
    pub(super) fn of(
        design: &'r OwnedModule,
        module: &str,
        declarations: &mut Declarations<'_>,
    ) -> Self {
        let design = design.operation();
        let module = HwModule::defined_in(design)
            .find(|known| known.name() == module)
            .expect("the elaboration has a module for each cell");
        let declared: HashMap<_, _> = design
            .body()
            .filter_map(|operation| Some((operation.string(HwModule::SYMBOL)?, operation)))
            .collect();
        let ports = module.ports();
        let of = |direction| {
            let ports = ports.iter().filter(move |port| port.direction == direction);
            ports.map(|port| port.value).collect()
        };
        Self {
            inputs: of(Direction::Input),
            outputs: of(Direction::Output),
            operations: module
                .operation()
                .body()
                .filter(|operation| *operation != module.operation().block_terminator())
                .map(|operation| match OpKind::read(operation) {
                    Some(OpKind::Instance { module, .. }) => {
                        (operation, Some(declarations.adopt(declared[module])))
                    }
                    _ => (operation, None),
                })
                .collect(),
        }
    }

    /// Copies the ops and returns the values of the outputs. `rename` takes the names of
    /// instances and registers to those of the design.
    pub(super) fn place<'m>(
        &self,
        rewriter: &Rewriter<'m>,
        inputs: impl IntoIterator<Item = Value<'m>>,
        rename: impl Fn(&str) -> String,
    ) -> Vec<Value<'m>> {
        let own_inputs = self.inputs.iter().copied();
        let mut values: HashMap<Value<'r>, Value<'m>> = own_inputs.zip(inputs).collect();
        let mut copies = Vec::with_capacity(self.operations.len());
        for (operation, symbol) in &self.operations {
            let copy = rewriter.copy(*operation);
            values.extend(operation.results().into_iter().zip(copy.results()));
            match (OpKind::read(*operation), symbol) {
                (Some(OpKind::Instance { name, .. }), Some(symbol)) => {
                    rewriter.retarget(copy, &rename(name), symbol);
                }
                (
                    Some(OpKind::Register(Register {
                        name: Some(name), ..
                    })),
                    _,
                ) => rewriter.rename_register(copy, &rename(name)),
                _ => {}
            }
            copies.push((copy, operation.operands()));
        }
        for (copy, operands) in copies {
            for (index, operand) in operands.into_iter().enumerate() {
                copy.set_operand(index, values[&operand]);
            }
        }
        self.outputs.iter().map(|output| values[output]).collect()
    }
}
