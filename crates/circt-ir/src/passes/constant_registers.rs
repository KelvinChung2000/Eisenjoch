use num_bigint::BigUint;

use crate::cell::Declarations;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::reachable_bits::{ones, ReachableBits};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::view::{Constant, Design, HwModule, Latch, OpKind, Register, Reset};

/// Looks at all registers and latches of a module together, so it also finds a bit that
/// only a loop through several of them keeps constant.
#[derive(Clone)]
pub(super) struct ConstantRegisters;

impl Pass for ConstantRegisters {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "constant-registers";
    const SUMMARY: &'static str = "Replace register and latch bits that never change";

    fn new(_: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self)
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let mut declarations = Declarations::of(&design);
        for module in design.modules() {
            let words = words_with_constants(module);
            rewrite_module(module, |rewriter| {
                for (operation, fields) in words {
                    replace_constant_fields(rewriter, &mut declarations, operation, &fields);
                }
            });
        }
        Ok(())
    }
}

fn words_with_constants(module: HwModule<'_>) -> Vec<(Operation<'_>, Vec<Field>)> {
    let reachable = ReachableBits::of(module);
    let states = module.operation().body().filter(|operation| {
        matches!(OpKind::read(*operation), Some(OpKind::Register(_)))
            || Latch::read(*operation).is_some()
    });
    let words = states.map(|state| {
        let word = state.results()[0];
        let bits = reachable.value(word);
        let fields = fields(word.width(state.api), &bits.variable(), bits.one());
        (state, fields)
    });
    words
        .filter(|(_, fields)| fields.iter().any(|field| field.constant.is_some()))
        .collect()
}

fn replace_constant_fields<'m>(
    rewriter: &mut Rewriter<'m>,
    declarations: &mut Declarations<'m>,
    state: Operation<'m>,
    fields: &[Field],
) {
    rewriter.insert_before(state, state);
    let variable: Vec<_> = fields.iter().filter(|f| f.constant.is_none()).collect();
    let narrow = (!variable.is_empty()).then(|| {
        if let Some(latch) = Latch::read(state) {
            let data = pick(rewriter, latch.data, &variable);
            return rewriter.latch_like(declarations, state, data);
        }
        let Some(OpKind::Register(register)) = OpKind::read(state) else {
            unreachable!("only registers and latches hold a state");
        };
        narrow_register(rewriter, state.results()[0], &register, &variable)
    });
    let mut below = narrow.map_or(0, |narrow| narrow.width(rewriter.api()));
    let parts: Vec<_> = fields
        .iter()
        .map(|field| match (&field.constant, narrow) {
            (None, Some(narrow)) => {
                below -= field.width;
                rewriter.extract(narrow, below, field.width)
            }
            (constant, _) => {
                let constant = constant.as_ref().expect("no state for a variable field");
                rewriter.constant(field.width, constant)
            }
        })
        .collect();
    let word = rewriter.concat(&parts);
    unsafe { rewriter.replace(state, word) };
}

/// Neighbouring bits that all are constant or all are variable.
struct Field {
    low_bit: u32,
    width: u32,
    constant: Option<BigUint>,
}

/// The fields of a word, the most significant one first.
fn fields(width: u32, variable: &BigUint, value: &BigUint) -> Vec<Field> {
    let mut fields: Vec<Field> = Vec::new();
    for bit in (0..width).rev() {
        let is_variable = variable.bit(bit.into());
        match fields.last_mut() {
            Some(field) if field.constant.is_none() == is_variable => {
                field.low_bit = bit;
                field.width += 1;
            }
            _ => fields.push(Field {
                low_bit: bit,
                width: 1,
                constant: (!is_variable).then(BigUint::default),
            }),
        }
    }
    for field in &mut fields {
        if let Some(constant) = &mut field.constant {
            *constant = (value >> field.low_bit) & ones(field.width);
        }
    }
    fields
}

fn pick<'m>(rewriter: &Rewriter<'m>, value: Value<'m>, fields: &[&Field]) -> Value<'m> {
    let parts = fields
        .iter()
        .map(|field| rewriter.extract(value, field.low_bit, field.width));
    rewriter.concat(&parts.collect::<Vec<_>>())
}

/// A register for the `fields` of `held` only.
fn narrow_register<'m>(
    rewriter: &Rewriter<'m>,
    held: Value<'m>,
    register: &Register<'m>,
    fields: &[&Field],
) -> Value<'m> {
    let width = fields.iter().map(|field| field.width).sum();
    let pick = |value| pick(rewriter, value, fields);
    let preset = register.preset.as_ref().map(|preset| {
        let bits = fields.iter().fold(BigUint::ZERO, |high, field| {
            let bits = (preset.value() >> field.low_bit) & ones(field.width);
            (high << field.width) | bits
        });
        Constant::new(width, &bits)
    });
    let name = register.name.unwrap_or_default();
    let narrow = rewriter.register(
        name,
        &Register {
            next: rewriter.constant(width, &BigUint::ZERO),
            enable: None,
            reset: register.reset.map(|reset| Reset {
                value: pick(reset.value),
                ..reset
            }),
            preset,
            ..*register
        },
    );
    let pick_or_hold = |value| if value == held { narrow } else { pick(value) };
    let next = pick_through_muxes(rewriter, register.next, &pick_or_hold);
    let next = register
        .enable
        .map_or(next, |enable| rewriter.mux(enable, next, narrow));
    let operation = narrow.defining_operation(rewriter.api());
    let operation = operation.expect("an op makes the register");
    operation.set_operand(0, next);
    narrow
}

/// Applies `pick` to the values that a chain of muxes chooses from, so that the
/// register still loads from a mux.
fn pick_through_muxes<'m>(
    rewriter: &Rewriter<'m>,
    value: Value<'m>,
    pick: &dyn Fn(Value<'m>) -> Value<'m>,
) -> Value<'m> {
    let api = rewriter.api();
    let mux = value.defining_operation(api).filter(|operation| {
        value.has_one_use(api) && OpKind::read(*operation) == Some(OpKind::Mux)
    });
    match mux.map(Operation::operands).as_deref() {
        Some(&[select, when_true, when_false]) => rewriter.mux(
            select,
            pick_through_muxes(rewriter, when_true, pick),
            pick_through_muxes(rewriter, when_false, pick),
        ),
        _ => pick(value),
    }
}
