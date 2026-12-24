use std::collections::HashMap;
use std::sync::Arc;

use num_bigint::BigUint;

use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure};
use crate::rewrite::{rewrite_greedily, Replacement, RewritePattern, Rewriter, Root};
use crate::target::TargetCosts;
use crate::view::{HwModule, OpKind, Register};

/// A register without a preset starts with zero, as in a device and in a two-state
/// simulator. Its bits therefore fold only to zero.
#[derive(Clone)]
pub(super) struct ConstantRegisters;

impl Pass for ConstantRegisters {
    type Unit<'m> = HwModule<'m>;

    const NAME: &'static str = "constant-registers";
    const SUMMARY: &'static str = "Replace register bits that only ever load one constant";

    fn new(_: Arc<dyn TargetCosts>) -> Self {
        Self
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), PassFailure> {
        rewrite_greedily(module, &[&ConstantBits])
    }
}

struct ConstantBits;

impl RewritePattern for ConstantBits {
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
        let width = held.width(root.api);
        let taken = Taken::by(root.api, &register, held);
        let fields = taken.fields(width);
        if fields.iter().all(|field| field.constant.is_none()) {
            return None;
        }
        let variable: Vec<_> = fields.iter().filter(|f| f.constant.is_none()).collect();
        let narrow =
            (!variable.is_empty()).then(|| narrow_register(rewriter, root, &register, &variable));
        let mut below = narrow.map_or(0, |narrow| narrow.width(root.api));
        let parts: Vec<_> = fields
            .iter()
            .map(|field| match (&field.constant, narrow) {
                (None, Some(narrow)) => {
                    below -= field.width;
                    rewriter.extract(narrow, below, field.width)
                }
                (constant, _) => {
                    let constant = constant.as_ref().expect("no register for a variable field");
                    rewriter.constant(field.width, constant)
                }
            })
            .collect();
        Some(vec![Replacement {
            operation: root,
            value: rewriter.concat(&parts),
        }])
    }
}

/// Neighbouring bits that all are constant or all are variable.
struct Field {
    low_bit: u32,
    width: u32,
    constant: Option<BigUint>,
}

/// The bits of a word that can be zero, and those that can be one.
#[derive(Clone, PartialEq, Eq)]
struct Taken {
    zero: BigUint,
    one: BigUint,
}

fn ones(width: u32) -> BigUint {
    (BigUint::from(1_u8) << width) - 1_u8
}

impl Taken {
    fn any(width: u32) -> Self {
        Self {
            zero: ones(width),
            one: ones(width),
        }
    }

    fn only(width: u32, value: &BigUint) -> Self {
        Self {
            zero: ones(width) ^ value,
            one: value.clone(),
        }
    }

    fn or(&self, other: &Self) -> Self {
        Self {
            zero: &self.zero | &other.zero,
            one: &self.one | &other.one,
        }
    }

    fn map(&self, change: impl Fn(&BigUint) -> BigUint) -> Self {
        Self {
            zero: change(&self.zero),
            one: change(&self.one),
        }
    }

    /// The values that the register starts with, resets to and loads. What it loads
    /// can depend on its own value, so this repeats until no bit takes a new value.
    fn by<'m>(api: &'static Api, register: &Register<'m>, held: Value<'m>) -> Self {
        let width = held.width(api);
        let start = register.preset.as_ref().map(|preset| preset.value());
        let mut taken = Self::only(width, &start.unwrap_or_default());
        loop {
            let mut known = HashMap::from([(held, taken.clone())]);
            let inputs = [Some(register.next), register.reset.map(|reset| reset.value)];
            let next = inputs
                .into_iter()
                .flatten()
                .fold(taken.clone(), |all, input| {
                    all.or(&Self::of(api, input, &mut known))
                });
            if next == taken {
                return taken;
            }
            taken = next;
        }
    }

    fn of<'m>(api: &'static Api, value: Value<'m>, known: &mut HashMap<Value<'m>, Self>) -> Self {
        if let Some(taken) = known.get(&value) {
            return taken.clone();
        }
        let width = value.width(api);
        let any = Self::any(width);
        let Some(operation) = value.defining_operation(api) else {
            return any;
        };
        let operands = operation.operands();
        let taken = match OpKind::read(operation) {
            Some(OpKind::Constant(constant)) => Self::only(width, &constant.value()),
            Some(OpKind::Mux) => match Self::of(api, operands[1], known) {
                taken if taken == any => taken,
                taken => taken.or(&Self::of(api, operands[2], known)),
            },
            Some(OpKind::Extract { low_bit }) => {
                Self::of(api, operands[0], known).map(|bits| (bits >> low_bit) & ones(width))
            }
            Some(OpKind::Concat) => operands.iter().fold(Self::any(0), |high, operand| {
                let low = Self::of(api, *operand, known);
                high.map(|bits| bits << operand.width(api)).or(&low)
            }),
            _ => any,
        };
        known.insert(value, taken.clone());
        taken
    }

    /// The fields of the word, the most significant one first.
    fn fields(&self, width: u32) -> Vec<Field> {
        let variable = &self.zero & &self.one;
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
                *constant = (&self.one >> field.low_bit) & ones(field.width);
            }
        }
        fields
    }
}

/// A register for the `fields` of `root` only.
fn narrow_register<'m>(
    rewriter: &Rewriter<'m>,
    root: Operation<'m>,
    register: &Register<'m>,
    fields: &[&Field],
) -> Value<'m> {
    let width = fields.iter().map(|field| field.width).sum();
    let pick = |value| {
        let parts = fields
            .iter()
            .map(|field| rewriter.extract(value, field.low_bit, field.width));
        rewriter.concat(&parts.collect::<Vec<_>>())
    };
    let preset = register.preset.as_ref().map(|preset| {
        fields.iter().fold(BigUint::ZERO, |high, field| {
            let bits = (preset.value() >> field.low_bit) & ones(field.width);
            (high << field.width) | bits
        })
    });
    let reset_value = register.reset.map(|reset| pick(reset.value));
    let unconnected = rewriter.constant(width, &BigUint::ZERO);
    let narrow = rewriter.register_like(root, unconnected, reset_value, preset.as_ref());
    let held = root.results()[0];
    let next = pick_through_muxes(rewriter, register.next, &|value| {
        if value == held {
            narrow.results()[0]
        } else {
            pick(value)
        }
    });
    narrow.set_operand(0, next);
    narrow.results()[0]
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
