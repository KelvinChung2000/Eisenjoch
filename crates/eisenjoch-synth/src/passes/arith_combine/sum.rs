use num_bigint::BigUint;

use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::rewrite::Rewriter;
use crate::view::OpKind;
use crate::word::Word;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::passes) struct Term<'m> {
    pub(in crate::passes) word: Word<'m>,
    pub(in crate::passes) negative: bool,
}

/// A sum or a difference with the nested ones that have no other reader.
pub(in crate::passes) struct Sum<'m> {
    pub(in crate::passes) root: Operation<'m>,
    pub(in crate::passes) nested: Vec<Operation<'m>>,
    /// The nonzero terms.
    pub(in crate::passes) terms: Vec<Term<'m>>,
}

impl Term<'_> {
    pub(super) fn negated_if(self, negate: bool) -> Self {
        Self {
            negative: self.negative != negate,
            ..self
        }
    }
}

impl<'m> Sum<'m> {
    pub(in crate::passes) fn read(api: &'static Api, sum: Word<'m>) -> Option<Self> {
        let (root, mut pending) = direct_terms(api, sum)?;
        pending.reverse();
        let mut nested = Vec::new();
        let mut terms = Vec::new();
        while let Some(term) = pending.pop() {
            let inner = direct_terms(api, term.word)
                .filter(|(inner, _)| *inner != root && term.word.has_one_reader(api));
            match inner {
                Some((operation, inner)) => {
                    nested.push(operation);
                    let inner = inner.into_iter().rev();
                    pending.extend(inner.map(|inner| inner.negated_if(term.negative)));
                }
                None => terms.push(term),
            }
        }
        Some(Self {
            root,
            nested,
            terms,
        })
    }
}

/// The terms of a sum or a difference, and the op that makes it.
pub(super) fn terms<'m>(
    api: &'static Api,
    sum: Word<'m>,
) -> Option<(Operation<'m>, Vec<Term<'m>>)> {
    let Sum { root, terms, .. } = Sum::read(api, sum)?;
    Some((root, terms))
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
