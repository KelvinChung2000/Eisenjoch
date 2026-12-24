use super::sum::{adders, build_sum, terms, Term};
use crate::operation::Operation;
use crate::rewrite::{Replacement, RewritePattern, Rewriter, Root};

/// `(a + b) - (a + c)` becomes `b - c`.
pub(super) struct CancelTerms;

impl RewritePattern for CancelTerms {
    fn roots(&self) -> &'static [Root] {
        &[Root::Add, Root::Sub]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Option<Vec<Replacement<'m>>> {
        let outer = terms(root)?;
        let inner: Vec<_> = outer
            .iter()
            .map(|term| Expansion::of(root, *term))
            .collect();
        let (left, right, remaining) = (1..outer.len())
            .flat_map(|right| (0..right).map(move |left| (left, right)))
            .find_map(|(left, right)| {
                let remaining = cancelled(&inner[left].terms, &inner[right].terms)?;
                Some((left, right, remaining))
            })?;
        let mut result = outer.clone();
        result.remove(right);
        result.splice(left..=left, remaining);
        if adders(&result) > adders(&outer) {
            return None;
        }

        let origins = [&inner[left], &inner[right]]
            .into_iter()
            .filter_map(|expansion| expansion.origin);
        rewriter.derive_from(&[root].into_iter().chain(origins).collect::<Vec<_>>());
        let width = root.results()[0].width(root.api);
        Some(vec![Replacement {
            operation: root,
            value: build_sum(rewriter, width, &result),
        }])
    }
}

struct Expansion<'m> {
    terms: Vec<Term<'m>>,
    origin: Option<Operation<'m>>,
}

impl<'m> Expansion<'m> {
    fn of(root: Operation<'m>, term: Term<'m>) -> Self {
        let source = term.value.defining_operation(root.api);
        match source.and_then(|source| Some((source, terms(source)?))) {
            None => Self {
                terms: vec![term],
                origin: None,
            },
            Some((origin, inner)) => Self {
                terms: inner
                    .into_iter()
                    .map(|inner| inner.negated_if(term.negative))
                    .collect(),
                origin: Some(origin),
            },
        }
    }
}

fn cancelled<'m>(left: &[Term<'m>], right: &[Term<'m>]) -> Option<Vec<Term<'m>>> {
    let mut remaining = Vec::new();
    let mut right = right.to_vec();
    for term in left {
        let opposite = term.negated_if(true);
        match right.iter().position(|candidate| *candidate == opposite) {
            Some(position) => {
                right.remove(position);
            }
            None => remaining.push(*term),
        }
    }
    let total = left.len() + right.len();
    remaining.extend(right);
    (remaining.len() < total).then_some(remaining)
}
