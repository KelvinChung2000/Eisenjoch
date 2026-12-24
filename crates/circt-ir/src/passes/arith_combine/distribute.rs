use num_bigint::BigUint;

use super::sum::{build_sum, terms, Term};
use crate::known_bits::{active_width, constant};
use crate::operation::{Operation, Value};
use crate::rewrite::{Replacement, RewritePattern, Rewriter, Root};
use crate::shift_add::ShiftAdd;
use crate::target::{Cost, Sites, TargetCosts};
use crate::view::OpKind;

/// `a * c + b * c` becomes `(a + b) * c`, and the same for a difference.
pub(super) struct FactorProducts<'c> {
    pub(super) costs: &'c dyn TargetCosts,
}

/// `(a << n) + (b << n)` becomes `(a + b) << n`, and the same for a difference.
pub(super) struct FactorShifts;

struct Pair<'m> {
    first: usize,
    second: usize,
    factor: Value<'m>,
    cofactors: [Vec<Value<'m>>; 2],
}

impl RewritePattern for FactorProducts<'_> {
    fn roots(&self) -> &'static [Root] {
        &[Root::Add, Root::Sub]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Option<Vec<Replacement<'m>>> {
        let terms = terms(root)?;
        let products = private_operands(root, &terms, |kind| *kind == OpKind::Mul);
        let pair = find_pair(&products, |left, right| {
            let factor = left.iter().find(|factor| right.contains(factor))?;
            Some((*factor, without(left, *factor), without(right, *factor)))
        })
        .filter(|pair| self.is_cheaper(root, &terms, pair))?;
        Some(factor_out(
            root,
            rewriter,
            terms,
            &pair,
            |sum, factor, rewriter| rewriter.mul(&[sum, factor]),
        ))
    }
}

impl FactorProducts<'_> {
    fn is_cheaper(&self, root: Operation<'_>, terms: &[Term<'_>], pair: &Pair<'_>) -> bool {
        let api = root.api;
        let width = root.results()[0].width(api);
        let area = |cost| self.costs.capacity().area(cost);
        let product_by_factor = |cofactor| area(self.product(root, pair.factor, cofactor));
        let factor = active_width(api, pair.factor);
        let cofactors = pair.cofactors.each_ref().map(|cofactor| {
            let active: u32 = cofactor.iter().map(|value| active_width(api, *value)).sum();
            active.min(width)
        });
        let sum_width = |[left, right]: [u32; 2]| {
            if terms[pair.first].negative == terms[pair.second].negative {
                width.min(left.max(right) + 1)
            } else {
                width
            }
        };
        let products = cofactors.map(|cofactor| width.min(cofactor + factor));
        let before = self.costs.adder(sum_width(products)).sites
            + cofactors.map(product_by_factor).into_iter().sum::<Sites>();
        let after =
            self.costs.adder(sum_width(cofactors)).sites + product_by_factor(sum_width(cofactors));
        after < before
    }

    fn product(&self, root: Operation<'_>, factor: Value<'_>, cofactor_width: u32) -> Cost {
        let width = root.results()[0].width(root.api);
        let area = |cost: &Cost| self.costs.capacity().area(*cost);
        let multiplier = self
            .costs
            .multiplier(cofactor_width, active_width(root.api, factor));
        match constant(root.api, factor) {
            Some(factor) if factor != BigUint::ZERO => {
                let adders = ShiftAdd::plan(self.costs, &factor, cofactor_width, width).cost();
                [multiplier, adders]
                    .into_iter()
                    .min_by_key(area)
                    .expect("there are two implementations")
            }
            _ => multiplier,
        }
    }
}

impl RewritePattern for FactorShifts {
    fn roots(&self) -> &'static [Root] {
        &[Root::Add, Root::Sub]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Option<Vec<Replacement<'m>>> {
        let terms = terms(root)?;
        let shifts = private_operands(root, &terms, |kind| *kind == OpKind::Shl);
        let pair = find_pair(&shifts, |left, right| {
            (left[1] == right[1]).then(|| (left[1], vec![left[0]], vec![right[0]]))
        })?;
        Some(factor_out(
            root,
            rewriter,
            terms,
            &pair,
            |sum, amount, rewriter| rewriter.shl(sum, amount),
        ))
    }
}

fn private_operands<'m>(
    root: Operation<'m>,
    terms: &[Term<'m>],
    is_factorable: impl Fn(&OpKind<'m>) -> bool,
) -> Vec<Option<Vec<Value<'m>>>> {
    terms
        .iter()
        .map(|term| {
            let source = term.value.defining_operation(root.api)?;
            let factorable =
                term.value.has_one_use(root.api) && is_factorable(&OpKind::read(source)?);
            factorable.then(|| source.operands())
        })
        .collect()
}

type Factoring<'m> = (Value<'m>, Vec<Value<'m>>, Vec<Value<'m>>);

fn find_pair<'m>(
    operands: &[Option<Vec<Value<'m>>>],
    factor: impl Fn(&[Value<'m>], &[Value<'m>]) -> Option<Factoring<'m>>,
) -> Option<Pair<'m>> {
    (1..operands.len())
        .flat_map(|second| (0..second).map(move |first| (first, second)))
        .find_map(|(first, second)| {
            let (factor, left, right) =
                factor(operands[first].as_ref()?, operands[second].as_ref()?)?;
            Some(Pair {
                first,
                second,
                factor,
                cofactors: [left, right],
            })
        })
}

fn without<'m>(values: &[Value<'m>], removed: Value<'m>) -> Vec<Value<'m>> {
    let mut values = values.to_vec();
    let position = values.iter().position(|value| *value == removed);
    values.remove(position.expect("the factor is an operand"));
    values
}

fn factor_out<'m>(
    root: Operation<'m>,
    rewriter: &mut Rewriter<'m>,
    mut terms: Vec<Term<'m>>,
    pair: &Pair<'m>,
    apply: impl Fn(Value<'m>, Value<'m>, &Rewriter<'m>) -> Value<'m>,
) -> Vec<Replacement<'m>> {
    let width = root.results()[0].width(root.api);
    let second = terms.remove(pair.second);
    let first = terms.remove(pair.first);
    let sources = [first, second].map(|term| {
        term.value
            .defining_operation(root.api)
            .expect("a factorable term is an op result")
    });
    rewriter.derive_from(&[root, sources[0], sources[1]]);
    let cofactor = |values: &[Value<'m>]| match values {
        [value] => *value,
        values => rewriter.mul(values),
    };
    let [left, right] = pair.cofactors.each_ref().map(|values| cofactor(values));
    let negative = first.negative && second.negative;
    let inner = [
        Term {
            value: left,
            ..first
        }
        .negated_if(negative),
        Term {
            value: right,
            ..second
        }
        .negated_if(negative),
    ];
    let sum = build_sum(rewriter, width, &inner);
    let value = apply(sum, pair.factor, rewriter);
    terms.insert(pair.first, Term { value, negative });
    vec![Replacement {
        operation: root,
        value: build_sum(rewriter, width, &terms),
    }]
}
