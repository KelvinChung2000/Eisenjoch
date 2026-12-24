use num_bigint::BigUint;

use crate::known_bits::constant;
use crate::operation::{Operation, Value};
use crate::rewrite::Rewriter;
use crate::target::{Picoseconds, TargetCosts};
use crate::timing;
use crate::view::OpKind;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Term<'m> {
    pub(super) value: Value<'m>,
    pub(super) negative: bool,
}

impl Term<'_> {
    pub(super) fn negated_if(self, negate: bool) -> Self {
        Self {
            negative: self.negative != negate,
            ..self
        }
    }
}

/// The nonzero terms of a sum or a difference. A nested one that has no other
/// use counts as part of it.
pub(super) fn terms(operation: Operation<'_>) -> Option<Vec<Term<'_>>> {
    let mut pending = direct_terms(operation)?;
    pending.reverse();
    let mut terms = Vec::new();
    while let Some(term) = pending.pop() {
        let nested = term
            .value
            .defining_operation(operation.api)
            .filter(|nested| *nested != operation && term.value.has_one_use(operation.api))
            .and_then(direct_terms);
        match nested {
            Some(nested) => pending.extend(
                nested
                    .into_iter()
                    .rev()
                    .map(|inner| inner.negated_if(term.negative)),
            ),
            None => terms.push(term),
        }
    }
    Some(terms)
}

fn direct_terms(operation: Operation<'_>) -> Option<Vec<Term<'_>>> {
    let subtracts = match OpKind::read(operation)? {
        OpKind::Add => false,
        OpKind::Sub => true,
        _ => return None,
    };
    let term = |(index, value)| Term {
        value,
        negative: subtracts && index == 1,
    };
    let is_zero = |term: &Term<'_>| {
        constant(operation.api, term.value).is_some_and(|value| value == BigUint::ZERO)
    };
    Some(
        operation
            .operands()
            .into_iter()
            .enumerate()
            .map(term)
            .filter(|term| !is_zero(term))
            .collect(),
    )
}

/// The adders that [`build_sum`] makes for `terms`.
pub(super) fn adders(terms: &[Term<'_>]) -> usize {
    let has_positive = terms.iter().any(|term| !term.negative);
    terms.len() - usize::from(has_positive)
}

pub(super) fn build_sum<'m>(rewriter: &Rewriter<'m>, width: u32, terms: &[Term<'m>]) -> Value<'m> {
    let of_sign = |negative| -> Vec<_> {
        terms
            .iter()
            .filter(|term| term.negative == negative)
            .map(|term| term.value)
            .collect()
    };
    let total = |values: &[Value<'m>]| match values {
        [] => None,
        [value] => Some(*value),
        values => Some(rewriter.add(values)),
    };
    let positive =
        total(&of_sign(false)).unwrap_or_else(|| rewriter.constant(width, &BigUint::ZERO));
    match total(&of_sign(true)) {
        None => positive,
        Some(negative) => rewriter.sub(positive, negative),
    }
}

/// The arrival of what [`build_sum`] makes for terms that arrive at `arrivals`.
/// Each arrival comes with the sign of its term.
pub(super) fn sum_arrival(
    costs: &dyn TargetCosts,
    width: u32,
    arrivals: &[(Picoseconds, bool)],
) -> Picoseconds {
    let total = |negative| {
        let of_sign = arrivals.iter().filter(|(_, sign)| *sign == negative);
        let latest = of_sign.clone().map(|(arrival, _)| *arrival).max()?;
        Some(latest + timing::sum(costs, width, of_sign.count()))
    };
    let positive = total(false).unwrap_or_default();
    total(true).map_or(positive, |negative| {
        positive.max(negative) + timing::sum(costs, width, 2)
    })
}
