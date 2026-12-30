use num_bigint::BigUint;

use crate::cell::Declarations;
use crate::operation::{Operation, Value};
use crate::reachable_bits::ones;
use crate::rewrite::Rewriter;
use crate::view::{Constant, HwModule, Latch, OpKind, Register, Reset};

/// A register or a latch that keeps only the bits in `kept`. The others take the value
/// that they have in `constant`.
pub(super) struct Narrowing<'m> {
    state: Operation<'m>,
    fields: Vec<Field>,
}

/// The registers and the latches of a module.
pub(super) fn states(module: HwModule<'_>) -> impl Iterator<Item = Operation<'_>> {
    module.operation().body().filter(|operation| {
        matches!(OpKind::read(*operation), Some(OpKind::Register(_)))
            || Latch::read(*operation).is_some()
    })
}

impl<'m> Narrowing<'m> {
    /// Returns `None` if the state keeps all its bits.
    pub(super) fn new(state: Operation<'m>, kept: &BigUint, constant: &BigUint) -> Option<Self> {
        let width = state.results()[0].width(state.api);
        let fields = fields(width, kept, constant);
        let is_narrower = fields.iter().any(|field| field.constant.is_some());
        is_narrower.then_some(Self { state, fields })
    }

    pub(super) fn apply(self, rewriter: &mut Rewriter<'m>, declarations: &mut Declarations<'m>) {
        let Self { state, fields } = self;
        rewriter.insert_before(state, state);
        let kept: Vec<_> = fields.iter().filter(|f| f.constant.is_none()).collect();
        let narrow = (!kept.is_empty()).then(|| {
            if let Some(latch) = Latch::read(state) {
                let data = pick(rewriter, latch.data, &kept);
                return rewriter.latch_like(declarations, state, data);
            }
            let Some(OpKind::Register(register)) = OpKind::read(state) else {
                unreachable!("only registers and latches hold a state");
            };
            narrow_register(rewriter, state.results()[0], &register, &kept)
        });
        let mut below = narrow.map_or(0, |narrow| narrow.width(rewriter.api()));
        let parts = fields.iter().map(|field| match (&field.constant, narrow) {
            (Some(constant), _) => rewriter.constant(field.width, constant),
            (None, Some(narrow)) => {
                below -= field.width;
                rewriter.extract(narrow, below, field.width)
            }
            (None, None) => unreachable!("a state with a kept bit has a register"),
        });
        let word = rewriter.concat(&parts.collect::<Vec<_>>());
        unsafe { rewriter.replace(state, word) };
    }
}

/// Neighbouring bits that all are constant or all are kept.
struct Field {
    low_bit: u32,
    width: u32,
    constant: Option<BigUint>,
}

/// The fields of a word, the most significant one first.
fn fields(width: u32, kept: &BigUint, constant: &BigUint) -> Vec<Field> {
    let mut fields: Vec<Field> = Vec::new();
    for bit in (0..width).rev() {
        let is_kept = kept.bit(bit.into());
        match fields.last_mut() {
            Some(field) if field.constant.is_none() == is_kept => {
                field.low_bit = bit;
                field.width += 1;
            }
            _ => fields.push(Field {
                low_bit: bit,
                width: 1,
                constant: (!is_kept).then(BigUint::default),
            }),
        }
    }
    for field in &mut fields {
        if let Some(value) = &mut field.constant {
            *value = (constant >> field.low_bit) & ones(field.width);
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
