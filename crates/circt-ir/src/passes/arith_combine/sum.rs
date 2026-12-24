use num_bigint::BigUint;

use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::rewrite::Rewriter;
use crate::target::{Picoseconds, TargetCosts};
use crate::timing;
use crate::view::OpKind;
use crate::word::Word;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Term<'m> {
    pub(super) word: Word<'m>,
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

/// The nonzero terms of a sum or a difference, and the op that makes it. A nested
/// one that has no other reader counts as part of it.
pub(super) fn terms<'m>(
    api: &'static Api,
    sum: Word<'m>,
) -> Option<(Operation<'m>, Vec<Term<'m>>)> {
    let (operation, mut pending) = direct_terms(api, sum)?;
    pending.reverse();
    let mut terms = Vec::new();
    while let Some(term) = pending.pop() {
        let nested = direct_terms(api, term.word)
            .filter(|(nested, _)| *nested != operation && term.word.has_one_reader(api));
        match nested {
            Some((_, nested)) => pending.extend(
                nested
                    .into_iter()
                    .rev()
                    .map(|inner| inner.negated_if(term.negative)),
            ),
            None => terms.push(term),
        }
    }
    Some((operation, terms))
}

/// The terms of the result of `root`.
pub(super) fn terms_of(root: Operation<'_>) -> Option<Vec<Term<'_>>> {
    let (_, terms) = terms(root.api, Word::whole(root.api, root.results()[0]))?;
    Some(terms)
}

fn direct_terms<'m>(api: &'static Api, sum: Word<'m>) -> Option<(Operation<'m>, Vec<Term<'m>>)> {
    let (operation, words) = sum.operands(api)?;
    let subtracts = match OpKind::read(operation)? {
        OpKind::Add => false,
        OpKind::Sub => true,
        _ => return None,
    };
    let terms = words.into_iter().enumerate().map(|(index, word)| Term {
        word,
        negative: subtracts && index == 1,
    });
    let is_zero = |term: &Term<'_>| term.word.constant(api) == Some(BigUint::ZERO);
    Some((operation, terms.filter(|term| !is_zero(term)).collect()))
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
            .map(|term| term.word.build(rewriter))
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
