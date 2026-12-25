use std::collections::{HashMap, HashSet};

use crate::estimate::{register_absorbs, Loaded};
use crate::ffi::Api;
use crate::known_bits::extent;
use crate::operation::{Operation, Value};
use crate::target::{Dsp, DspId, Sites, TargetCosts};
use crate::view::OpKind;

/// The adder that a value feeds and nothing else. A DSP takes in the adder of its
/// product.
#[derive(Clone, Copy)]
pub(crate) struct Accumulation<'m> {
    pub(crate) adder: Operation<'m>,
    /// The operand of the adder that carries the value.
    pub(crate) operand: Value<'m>,
    /// Whether a register holds the value in front of the adder.
    is_registered: bool,
}

/// The register that the result of `operation` goes to and nowhere else.
pub(crate) fn only_register<'m>(operation: Operation<'m>) -> Option<Value<'m>> {
    let value = operation.results()[0];
    let (user, _) = only_user(operation, value)?;
    match OpKind::read(user) {
        Some(OpKind::Register(register)) => {
            let held = user.results()[0];
            let data = Loaded::of(operation.api, register.next, held).data;
            starts_with(operation.api, data, value).then_some(held)
        }
        _ => None,
    }
}

/// The multiplication whose result is all that a register holds.
pub(crate) fn held_product(register: Operation<'_>) -> Option<Operation<'_>> {
    let OpKind::Register(kind) = OpKind::read(register)? else {
        return None;
    };
    let held = register.results()[0];
    let data = Loaded::of(register.api, kind.next, held).data;
    let source = lowest_source(register.api, data)?.defining_operation(register.api)?;
    let is_product = OpKind::read(source)? == OpKind::Mul && only_register(source) == Some(held);
    is_product.then_some(source)
}

impl<'m> Accumulation<'m> {
    /// The product or the sum behind `value` that only one adder reads.
    pub(crate) fn behind(api: &'static Api, value: Value<'m>) -> Option<(Operation<'m>, Self)> {
        let source = lowest_source(api, value)?.defining_operation(api)?;
        let source = match OpKind::read(source)? {
            OpKind::Add | OpKind::Sub | OpKind::Mul => source,
            OpKind::Register(_) => held_product(source)?,
            _ => return None,
        };
        Some((source, Self::of(source)?))
    }

    /// The value may go through one register if it is a product.
    pub(crate) fn of(operation: Operation<'m>) -> Option<Self> {
        let register = match OpKind::read(operation) {
            Some(OpKind::Mul) => only_register(operation),
            _ => None,
        };
        let value = register.unwrap_or(operation.results()[0]);
        let (adder, operand) = only_user(operation, value)?;
        let operands = adder.operands();
        let is_addend = operands.iter().filter(|other| **other == operand).count() == 1
            && starts_with(operation.api, operand, value);
        match OpKind::read(adder) {
            Some(OpKind::Add | OpKind::Sub) if is_addend => Some(Self {
                adder,
                operand,
                is_registered: register.is_some(),
            }),
            _ => None,
        }
    }

    fn sum(&self) -> Value<'m> {
        self.adder.results()[0]
    }

    fn width(&self) -> u32 {
        extent(self.adder.api, self.sum()).width
    }

    /// Whether `dsp` can take in the adder if it computes the product.
    pub(crate) fn fits(&self, dsp: &Dsp) -> bool {
        dsp.adder.is_some_and(|adder| {
            self.width() <= adder.width && (!self.is_registered || adder.adds_registered_products)
        })
    }
}

/// The LUT sites that each product saves because its DSP takes in one addition of
/// its sum. Each product comes with its cell if it has only one, because a cascade of
/// several already uses its adders.
pub(crate) fn absorbed_adders(
    costs: &dyn TargetCosts,
    products: &[(Operation<'_>, Option<DspId>)],
) -> Vec<Sites> {
    let accumulations: Vec<_> = products
        .iter()
        .map(|(product, cell)| {
            let dsp = &costs.dsps()[cell.as_ref()?.0];
            Accumulation::of(*product).filter(|sum| sum.fits(dsp))
        })
        .collect();
    let mut products_in: HashMap<Value<'_>, u64> = HashMap::new();
    for accumulation in accumulations.iter().flatten() {
        *products_in.entry(accumulation.sum()).or_default() += 1;
    }
    let share = |accumulation: &Accumulation<'_>| {
        let products = products_in[&accumulation.sum()];
        let additions = accumulation.adder.operands().len() as u64 - 1;
        Sites(costs.adder(accumulation.width()).sites.0 * additions.min(products) / products)
    };
    let shares = accumulations
        .iter()
        .map(|sum| sum.as_ref().map_or(Sites(0), share));
    shares.collect()
}

/// The op with logic that all bits of `value` go to, and the operand that takes
/// them. A register that holds `value` does not count as its own user.
fn only_user<'m>(origin: Operation<'m>, value: Value<'m>) -> Option<(Operation<'m>, Value<'m>)> {
    let mut wires = vec![value];
    let mut seen = HashSet::new();
    let mut found: Option<(Operation<'m>, Value<'m>)> = None;
    while let Some(wire) = wires.pop() {
        for user in wire.users(origin.api) {
            if passes_on(user, wire) {
                let result = user.results()[0];
                wires.extend(seen.insert(result).then_some(result));
            } else if user.results() == [value] {
                continue;
            } else if found.is_some_and(|other| other != (user, wire)) {
                return None;
            } else {
                found = Some((user, wire));
            }
        }
    }
    found
}

/// The op has no logic of its own after technology mapping.
fn passes_on<'m>(operation: Operation<'m>, wire: Value<'m>) -> bool {
    match OpKind::read(operation) {
        Some(OpKind::Concat | OpKind::Extract { .. } | OpKind::Replicate) => true,
        Some(OpKind::Mux) => operation.operands()[0] != wire && register_absorbs(operation),
        _ => false,
    }
}

/// Whether the lowest bit of `word` is the lowest bit of `value`. A DSP takes in
/// only an adder or a register at that position.
fn starts_with<'m>(api: &'static Api, word: Value<'m>, value: Value<'m>) -> bool {
    lowest_source(api, word) == Some(value)
}

/// The value behind the wires of `word` that has the same lowest bit.
fn lowest_source<'m>(api: &'static Api, mut word: Value<'m>) -> Option<Value<'m>> {
    let mut bit = 0;
    while let Some(operation) = word.defining_operation(api) {
        let operands = operation.operands();
        match OpKind::read(operation) {
            Some(OpKind::Extract { low_bit }) => {
                bit += low_bit;
                word = operands[0];
            }
            Some(OpKind::Concat) => {
                for operand in operands.into_iter().rev() {
                    word = operand;
                    if bit < operand.width(api) {
                        break;
                    }
                    bit -= operand.width(api);
                }
            }
            _ => break,
        }
    }
    (bit == 0).then_some(word)
}
