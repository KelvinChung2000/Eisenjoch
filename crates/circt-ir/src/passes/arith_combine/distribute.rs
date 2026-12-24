use super::sum::{build_sum, sum_arrival, terms_of, Term};
use crate::operation::{Operation, Value};
use crate::product::{Factor, Product};
use crate::rewrite::{Replacement, RewritePattern, Rewriter, Root, TimedPattern};
use crate::target::{Cost, Extent, Picoseconds, Sites, TargetCosts};
use crate::timing::{self, Timing};
use crate::view::OpKind;
use crate::word::Word;

/// `a * c + b * c` becomes `(a + b) * c`, and the same for a difference.
pub(super) struct FactorProducts<'c> {
    pub(super) costs: &'c dyn TargetCosts,
}

/// As [`FactorProducts`], but the adder in front of the multiplication may lengthen
/// any path.
pub(in crate::passes) struct FactorEveryProduct<'c> {
    pub(in crate::passes) costs: &'c dyn TargetCosts,
}

/// `(a << n) + (b << n)` becomes `(a + b) << n`, and the same for a difference.
pub(super) struct FactorShifts<'c> {
    pub(super) costs: &'c dyn TargetCosts,
}

struct Pair<'m> {
    first: usize,
    second: usize,
    factor: Word<'m>,
    cofactors: [Vec<Word<'m>>; 2],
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
        self.factor(root, rewriter, |terms, pair| {
            timing.allows(root, self.arrival(root, terms, pair, timing))
        })
    }
}

impl RewritePattern for FactorEveryProduct<'_> {
    fn roots(&self) -> &'static [Root] {
        &[Root::Add, Root::Sub]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Option<Vec<Replacement<'m>>> {
        FactorProducts { costs: self.costs }.factor(root, rewriter, |_, _| true)
    }
}

impl FactorProducts<'_> {
    fn factor<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
        is_allowed: impl Fn(&[Term<'m>], &Pair<'m>) -> bool,
    ) -> Option<Vec<Replacement<'m>>> {
        let terms = terms_of(root)?;
        let products = private_operands(root, &terms, |kind| *kind == OpKind::Mul);
        let shared_factor = |left: &[Word<'m>], right: &[Word<'m>]| {
            let is_shared = |factor: &Word<'m>| {
                let position = right
                    .iter()
                    .position(|other| other.equals(root.api, *factor));
                position.map(|position| (*factor, position))
            };
            let (index, (factor, other)) = (0..)
                .zip(left)
                .find_map(|(index, factor)| Some((index, is_shared(factor)?)))?;
            Some((factor, without(left, index), without(right, other)))
        };
        let pair = find_pair(&products, shared_factor, |pair| {
            self.is_cheaper(root, &terms, pair) && is_allowed(&terms, pair)
        })?;
        Some(factor_out(
            root,
            rewriter,
            terms,
            &pair,
            |sum, factor, rewriter| rewriter.mul(&[sum, factor]),
        ))
    }

    fn is_cheaper(&self, root: Operation<'_>, terms: &[Term<'_>], pair: &Pair<'_>) -> bool {
        let Some(factor) = Factor::of(root.api, pair.factor) else {
            return true;
        };
        let area = |cost| self.costs.capacity().area(cost);
        let width = pair.factor.width();
        let cofactors = cofactor_extents(root, pair);
        let products = cofactors.map(|cofactor| Product::new(cofactor, factor.clone(), width));
        let sum = |extents| {
            self.costs
                .adder(sum_extent(terms, pair, extents, width).width)
        };
        let before = sum(products.each_ref().map(Product::extent)).sites
            + products
                .iter()
                .map(|product| area(self.cost(product)))
                .sum::<Sites>();
        let factored = Product::new(sum_extent(terms, pair, cofactors, width), factor, width);
        sum(cofactors).sites + area(self.cost(&factored)) < before
    }

    fn arrival<'m>(
        &self,
        root: Operation<'m>,
        terms: &[Term<'m>],
        pair: &Pair<'m>,
        timing: &Timing<'m>,
    ) -> Picoseconds {
        let api = root.api;
        let width = pair.factor.width();
        let inner = sum_extent(terms, pair, cofactor_extents(root, pair), width);
        let multiplier = Factor::of(api, pair.factor).map_or(Picoseconds(0), |factor| {
            timing::multiplier(self.costs, &Product::new(inner, factor, width))
        });
        let cofactors = pair.cofactors.each_ref().map(|words| {
            let arrivals = words.iter().map(|word| timing.arrival(word.value));
            arrivals.max().unwrap_or_default() + timing::product(self.costs, api, words)
        });
        let sum = cofactors[0].max(cofactors[1]) + timing::sum(self.costs, inner.width, 2);
        let factored = sum.max(timing.arrival(pair.factor.value)) + multiplier;
        factored_arrival(self.costs, timing, root, terms, pair, factored)
    }

    fn cost(&self, product: &Product) -> Cost {
        let forms = [
            Some(product.in_luts(self.costs)),
            product.in_dsps(self.costs),
        ];
        let forms = forms.into_iter().flatten();
        forms
            .min_by_key(|cost| self.costs.capacity().area(*cost))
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
    let rest = rest.map(|index| {
        (
            timing.arrival(terms[index].word.value),
            terms[index].negative,
        )
    });
    let arrivals: Vec<_> = rest.chain([(factored, negative)]).collect();
    sum_arrival(costs, root.results()[0].width(root.api), &arrivals)
}

fn cofactor_extents(root: Operation<'_>, pair: &Pair<'_>) -> [Extent; 2] {
    pair.cofactors.each_ref().map(|words| {
        let extents = words.iter().map(|word| word.extent(root.api));
        let product = extents.reduce(Extent::times);
        product.map_or(Extent::unsigned(1), |extent| {
            extent.within(pair.factor.width())
        })
    })
}

/// The extent of the sum of the terms of `pair`, when these have `extents`.
fn sum_extent(terms: &[Term<'_>], pair: &Pair<'_>, extents: [Extent; 2], width: u32) -> Extent {
    let sum = extents[0].including(extents[1]).with_carries(2);
    let is_difference = terms[pair.first].negative != terms[pair.second].negative;
    Extent {
        signed: sum.signed || is_difference,
        ..sum
    }
    .within(width)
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
        let terms = terms_of(root)?;
        let shifts = private_operands(root, &terms, |kind| *kind == OpKind::Shl);
        let width = root.results()[0].width(root.api);
        let same_amount = |left: &[Word<'m>], right: &[Word<'m>]| {
            let is_shared = left[1].equals(root.api, right[1]);
            is_shared.then(|| (left[1], vec![left[0]], vec![right[0]]))
        };
        let pair = find_pair(&shifts, same_amount, |pair| {
            let cofactors = pair.cofactors.iter().flatten();
            let latest = cofactors.map(|word| timing.arrival(word.value)).max();
            let sum = latest.unwrap_or_default() + timing::sum(self.costs, width, 2);
            let shifted =
                sum.max(timing.arrival(pair.factor.value)) + timing::shift(self.costs, width);
            let arrival = factored_arrival(self.costs, timing, root, &terms, pair, shifted);
            timing.allows(root, arrival)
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

/// The operands of each term that is a factorable op without another reader.
fn private_operands<'m>(
    root: Operation<'m>,
    terms: &[Term<'m>],
    is_factorable: impl Fn(&OpKind<'m>) -> bool,
) -> Vec<Option<Vec<Word<'m>>>> {
    let operands = terms.iter().map(|term| {
        let (source, operands) = term.word.operands(root.api)?;
        let factorable =
            term.word.has_one_reader(root.api) && is_factorable(&OpKind::read(source)?);
        factorable.then_some(operands)
    });
    operands.collect()
}

type Factoring<'m> = (Word<'m>, Vec<Word<'m>>, Vec<Word<'m>>);

fn find_pair<'m>(
    operands: &[Option<Vec<Word<'m>>>],
    factor: impl Fn(&[Word<'m>], &[Word<'m>]) -> Option<Factoring<'m>>,
    is_better: impl Fn(&Pair<'m>) -> bool,
) -> Option<Pair<'m>> {
    (1..operands.len())
        .flat_map(|second| (0..second).map(move |first| (first, second)))
        .filter_map(|(first, second)| {
            let (factor, left, right) =
                factor(operands[first].as_ref()?, operands[second].as_ref()?)?;
            Some(Pair {
                first,
                second,
                factor,
                cofactors: [left, right],
            })
        })
        .find(is_better)
}

fn without<'m>(words: &[Word<'m>], index: usize) -> Vec<Word<'m>> {
    [&words[..index], &words[index + 1..]].concat()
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
        let source = term.word.value.defining_operation(root.api);
        source.expect("a factorable term is an op result")
    });
    rewriter.derive_from(&[root, sources[0], sources[1]]);
    let cofactor = |words: &[Word<'m>]| {
        let values: Vec<_> = words.iter().map(|word| word.build(rewriter)).collect();
        let product = match values.as_slice() {
            [value] => *value,
            values => rewriter.mul(values),
        };
        Word::whole(root.api, product)
    };
    let [left, right] = pair.cofactors.each_ref().map(|words| cofactor(words));
    let negative = first.negative && second.negative;
    let inner = [
        Term {
            word: left,
            ..first
        }
        .negated_if(negative),
        Term {
            word: right,
            ..second
        }
        .negated_if(negative),
    ];
    let sum = build_sum(rewriter, width, &inner);
    let value = apply(sum, pair.factor.build(rewriter), rewriter);
    terms.insert(
        pair.first,
        Term {
            word: Word::whole(root.api, value),
            negative,
        },
    );
    vec![Replacement {
        operation: root,
        value: build_sum(rewriter, width, &terms),
    }]
}
