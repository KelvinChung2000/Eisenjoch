use super::sum::{build_sum, sum_arrival, terms, Term};
use crate::known_bits::active_width;
use crate::operation::{Operation, Value};
use crate::product::{Factor, Product};
use crate::rewrite::{Replacement, Rewriter, Root, TimedPattern};
use crate::target::{Cost, Extent, Picoseconds, Sites, TargetCosts};
use crate::timing::{self, Timing};
use crate::view::OpKind;

/// `a * c + b * c` becomes `(a + b) * c`, and the same for a difference.
pub(super) struct FactorProducts<'c> {
    pub(super) costs: &'c dyn TargetCosts,
}

/// `(a << n) + (b << n)` becomes `(a + b) << n`, and the same for a difference.
pub(super) struct FactorShifts<'c> {
    pub(super) costs: &'c dyn TargetCosts,
}

struct Pair<'m> {
    first: usize,
    second: usize,
    factor: Value<'m>,
    cofactors: [Vec<Value<'m>>; 2],
}

impl TimedPattern for FactorProducts<'_> {
    fn roots(&self) -> &'static [Root] {
        &[Root::Add, Root::Sub]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
        timing: &Timing<'m>,
    ) -> Option<Vec<Replacement<'m>>> {
        let terms = terms(root)?;
        let products = private_operands(root, &terms, |kind| *kind == OpKind::Mul);
        let pair = find_pair(&products, |left, right| {
            let factor = left.iter().find(|factor| right.contains(factor))?;
            Some((*factor, without(left, *factor), without(right, *factor)))
        })
        .filter(|pair| self.is_cheaper(root, &terms, pair))
        .filter(|pair| timing.allows(root, self.arrival(root, &terms, pair, timing)))?;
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
        let cofactors = cofactor_widths(root, pair);
        let sum_width = |widths| sum_width(root, terms, pair, widths);
        let products = cofactors.map(|cofactor| width.min(cofactor + factor));
        let before = self.costs.adder(sum_width(products)).sites
            + cofactors.map(product_by_factor).into_iter().sum::<Sites>();
        let after =
            self.costs.adder(sum_width(cofactors)).sites + product_by_factor(sum_width(cofactors));
        after < before
    }

    fn arrival<'m>(
        &self,
        root: Operation<'m>,
        terms: &[Term<'m>],
        pair: &Pair<'m>,
        timing: &Timing<'m>,
    ) -> Picoseconds {
        let api = root.api;
        let width = root.results()[0].width(api);
        let inner_width = sum_width(root, terms, pair, cofactor_widths(root, pair));
        let multiplier = Factor::of(api, pair.factor).map_or(Picoseconds(0), |factor| {
            let product = Product::new(Extent::unsigned(inner_width), factor, width);
            timing::multiplier(self.costs, &product)
        });
        let cofactors = pair.cofactors.each_ref().map(|values| {
            let arrivals = values.iter().map(|value| timing.arrival(*value));
            arrivals.max().unwrap_or_default() + timing::product(self.costs, api, values)
        });
        let inner = cofactors[0].max(cofactors[1]) + timing::sum(self.costs, inner_width, 2);
        let factored = inner.max(timing.arrival(pair.factor)) + multiplier;
        factored_arrival(self.costs, timing, root, terms, pair, factored)
    }

    fn product(&self, root: Operation<'_>, factor: Value<'_>, cofactor_width: u32) -> Cost {
        let width = root.results()[0].width(root.api);
        let area = |cost: &Cost| self.costs.capacity().area(*cost);
        let Some(factor) = Factor::of(root.api, factor) else {
            return Cost::default();
        };
        let product = Product::new(Extent::unsigned(cofactor_width), factor, width);
        [
            Some(product.in_luts(self.costs)),
            product.in_dsps(self.costs),
        ]
        .into_iter()
        .flatten()
        .min_by_key(area)
        .expect("each product has a form in LUTs")
    }
}

/// The arrival of the sum where the pair of terms arrives at `factored`.
fn factored_arrival<'m>(
    costs: &dyn TargetCosts,
    timing: &Timing<'m>,
    root: Operation<'m>,
    terms: &[Term<'m>],
    pair: &Pair<'m>,
    factored: Picoseconds,
) -> Picoseconds {
    let paired = [pair.first, pair.second];
    let negative = paired.iter().all(|index| terms[*index].negative);
    let rest = (0..terms.len()).filter(|index| !paired.contains(index));
    let rest = rest.map(|index| (timing.arrival(terms[index].value), terms[index].negative));
    let arrivals: Vec<_> = rest.chain([(factored, negative)]).collect();
    sum_arrival(costs, root.results()[0].width(root.api), &arrivals)
}

fn cofactor_widths(root: Operation<'_>, pair: &Pair<'_>) -> [u32; 2] {
    let api = root.api;
    let width = root.results()[0].width(api);
    pair.cofactors.each_ref().map(|cofactor| {
        let active: u32 = cofactor.iter().map(|value| active_width(api, *value)).sum();
        active.min(width)
    })
}

/// The width of the sum of the terms of `pair`, when these have `widths` bits.
fn sum_width(root: Operation<'_>, terms: &[Term<'_>], pair: &Pair<'_>, widths: [u32; 2]) -> u32 {
    let width = root.results()[0].width(root.api);
    if terms[pair.first].negative == terms[pair.second].negative {
        width.min(widths[0].max(widths[1]) + 1)
    } else {
        width
    }
}

impl TimedPattern for FactorShifts<'_> {
    fn roots(&self) -> &'static [Root] {
        &[Root::Add, Root::Sub]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
        timing: &Timing<'m>,
    ) -> Option<Vec<Replacement<'m>>> {
        let terms = terms(root)?;
        let shifts = private_operands(root, &terms, |kind| *kind == OpKind::Shl);
        let pair = find_pair(&shifts, |left, right| {
            (left[1] == right[1]).then(|| (left[1], vec![left[0]], vec![right[0]]))
        })?;
        let width = root.results()[0].width(root.api);
        let sum = pair.cofactors.iter().flatten();
        let sum = sum.map(|value| timing.arrival(*value)).max();
        let sum = sum.unwrap_or_default() + timing::sum(self.costs, width, 2);
        let shifted = sum.max(timing.arrival(pair.factor)) + timing::shift(self.costs, width);
        let arrival = factored_arrival(self.costs, timing, root, &terms, &pair, shifted);
        if !timing.allows(root, arrival) {
            return None;
        }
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
