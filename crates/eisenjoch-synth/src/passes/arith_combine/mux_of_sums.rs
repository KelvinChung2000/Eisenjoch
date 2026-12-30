use std::collections::HashSet;

use num_bigint::BigUint;

use super::sum::{adders, build_sum, terms, Term};
use crate::operation::{Operation, Value};
use crate::rewrite::{Replacement, Rewriter, Root, TimedPattern};
use crate::target::{self, Sites, TargetCosts};
use crate::timing::{Addend, Arrival, Slack};
use crate::view::OpKind;
use crate::word::Word;

/// A mux of two sums becomes one sum of muxed terms. An arm that is a single
/// value counts as a sum of one term.
pub(super) struct MuxOfSums<'c> {
    pub(super) costs: &'c dyn TargetCosts,
}

impl TimedPattern for MuxOfSums<'_> {
    fn roots(&self) -> &'static [Root] {
        &[Root::Mux]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
        slack: &Slack<'_, 'm>,
    ) -> Option<Vec<Replacement<'m>>> {
        let &[select, when_true, when_false] = root.operands().as_slice() else {
            unreachable!("a verified mux has three operands");
        };
        let arms = [when_true, when_false].map(|value| Arm::read(root, value));
        let origins: Vec<_> = arms.iter().filter_map(|arm| arm.origin).collect();
        if origins.is_empty() || arms.iter().any(|arm| arm.is_held_register(root)) {
            return None;
        }
        let width = when_true.width(root.api);
        let merged = MergedSum::of(&arms);
        let dying = arms.iter().map(|arm| arm.dying_sites(self.costs)).sum();
        if merged.sites(self.costs, width)
            >= self.costs.mux(width, target::Choice::TwoValues).sites + dying
        {
            return None;
        }
        if !slack.allows(&[(root, merged.arrival(slack, select, width))]) {
            return None;
        }

        rewriter.derive_from(&[&[root], origins.as_slice()].concat());
        Some(vec![Replacement {
            operation: root,
            value: merged.build(rewriter, select, width),
        }])
    }
}

struct Arm<'m> {
    value: Value<'m>,
    terms: Vec<Term<'m>>,
    origin: Option<Operation<'m>>,
    dies: bool,
}

impl<'m> Arm<'m> {
    fn read(root: Operation<'m>, value: Value<'m>) -> Self {
        let word = Word::of(root.api, value);
        let alone = || Term {
            word,
            negative: false,
        };
        let (origin, terms) = terms(root.api, word).unzip();
        Self {
            value,
            dies: word.has_one_reader(root.api),
            origin,
            terms: terms.unwrap_or_else(|| vec![alone()]),
        }
    }

    fn dying_sites(&self, costs: &dyn TargetCosts) -> Sites {
        let sum = self.origin.filter(|_| self.dies);
        sum.map_or(Sites(0), |sum| {
            let width = sum.results()[0].width(sum.api);
            let additions = adders(&self.terms) as u64;
            let negative = self.terms.iter().filter(|term| term.negative).count() as u64;
            let subtractions = negative.min(additions);
            costs.subtractor(width).sites * subtractions
                + costs.adder(width).sites * (additions - subtractions)
        })
    }

    fn is_held_register(&self, root: Operation<'m>) -> bool {
        let Some(register) = self.value.defining_operation(root.api) else {
            return false;
        };
        matches!(OpKind::read(register), Some(OpKind::Register(_))) && drives_only(root, register)
    }
}

fn drives_only<'m>(mux: Operation<'m>, register: Operation<'m>) -> bool {
    let mut visited = HashSet::from([mux.results()[0]]);
    let mut pending = vec![mux.results()[0]];
    while let Some(value) = pending.pop() {
        for user in value.users(mux.api) {
            if user == register {
                continue;
            }
            if OpKind::read(user) != Some(OpKind::Mux) || user.operands()[0] == value {
                return false;
            }
            let result = user.results()[0];
            if visited.insert(result) {
                pending.push(result);
            }
        }
    }
    true
}

enum Choice<'m> {
    OneOf {
        when_true: Term<'m>,
        when_false: Term<'m>,
    },
    OnlyWhen {
        select: bool,
        term: Term<'m>,
    },
}

struct MergedSum<'m> {
    common: Vec<Term<'m>>,
    choices: Vec<Choice<'m>>,
}

impl<'m> MergedSum<'m> {
    fn of([when_true, when_false]: &[Arm<'m>; 2]) -> Self {
        let mut rest_false = when_false.terms.clone();
        let mut take = |wanted: &dyn Fn(&Term<'m>) -> bool| {
            let position = rest_false.iter().position(wanted)?;
            Some(rest_false.remove(position))
        };
        let mut common = Vec::new();
        let mut rest_true = Vec::new();
        for term in &when_true.terms {
            match take(&|other| other == term) {
                Some(shared) => common.push(shared),
                None => rest_true.push(*term),
            }
        }
        let mut choices = Vec::new();
        let mut unpaired = Vec::new();
        for when_true in rest_true {
            match take(&|other| other.negative == when_true.negative) {
                Some(when_false) => choices.push(Choice::OneOf {
                    when_true,
                    when_false,
                }),
                None => unpaired.push(when_true),
            }
        }
        for when_true in unpaired {
            choices.push(match take(&|_| true) {
                Some(when_false) => Choice::OneOf {
                    when_true,
                    when_false,
                },
                None => Choice::OnlyWhen {
                    select: true,
                    term: when_true,
                },
            });
        }
        choices.extend(rest_false.into_iter().map(|term| Choice::OnlyWhen {
            select: false,
            term,
        }));
        Self { common, choices }
    }

    fn sites(&self, costs: &dyn TargetCosts, width: u32) -> Sites {
        let negates = self.choices.iter().any(Choice::is_a_conditional_negation);
        let operands = self.common.len() + self.choices.len();
        let adders = operands.saturating_sub(1).max(usize::from(negates));
        let muxes = self.choices.len().saturating_sub(adders);
        let chosen = self.choices.len() - muxes;
        let subtracted = self.common.iter().filter(|term| term.negative).count();
        let subtracted = subtracted.min(adders - chosen);
        costs
            .adder_of_choice(width, target::Choice::TwoValues)
            .sites
            * chosen as u64
            + costs.subtractor(width).sites * subtracted as u64
            + costs.adder(width).sites * (adders - chosen - subtracted) as u64
            + costs.mux(width, target::Choice::TwoValues).sites * muxes as u64
    }

    fn arrival(&self, slack: &Slack<'_, 'm>, select: Value<'m>, width: u32) -> Arrival {
        let select = slack.arrival(select);
        let common = self.common.iter();
        let common = common.map(|term| slack.addend(term.word.value));
        let choices = self.choices.iter().map(|choice| {
            let inputs = choice.inputs();
            let inputs = inputs.map(|term| slack.arrival(term.word.value));
            let inputs: Vec<_> = inputs.chain([select]).collect();
            Addend::word(slack.gates(&inputs))
        });
        let negations = self.choices.iter();
        let negations = negations.filter(|choice| choice.is_a_conditional_negation());
        let addends = common
            .chain(choices)
            .chain(negations.map(|_| Addend::carry(select)));
        slack.sum(width, &addends.collect::<Vec<_>>())
    }

    fn build(self, rewriter: &Rewriter<'m>, select: Value<'m>, width: u32) -> Value<'m> {
        let mut terms = self.common;
        for choice in self.choices {
            let (term, carry) = choice.build(rewriter, select, width);
            if let Some(carry) = carry {
                add_carry(rewriter, &mut terms, carry, width);
            }
            terms.push(term);
        }
        build_sum(rewriter, width, &terms)
    }
}

fn add_carry<'m>(rewriter: &Rewriter<'m>, terms: &mut Vec<Term<'m>>, carry: Value<'m>, width: u32) {
    let fixed = terms.iter_mut().find_map(|term| {
        let value = term.word.constant(rewriter.api())?;
        Some((term, value))
    });
    match fixed {
        Some((term, value)) => {
            let step = match term.negative {
                true => (BigUint::from(1_u8) << width) - 1_u8,
                false => BigUint::from(1_u8),
            };
            let with_carry = rewriter.constant(width, &(value + step));
            let chosen = rewriter.mux(carry, with_carry, term.word.build(rewriter));
            term.word = Word::whole(rewriter.api(), chosen);
        }
        None => terms.push(Term {
            word: Word::whole(rewriter.api(), rewriter.zero_extend(carry, width)),
            negative: false,
        }),
    }
}

impl<'m> Choice<'m> {
    fn inputs(&self) -> impl Iterator<Item = &Term<'m>> {
        let (first, second) = match self {
            Self::OneOf {
                when_true,
                when_false,
            } if when_true.word == when_false.word => (when_true, None),
            Self::OneOf {
                when_true,
                when_false,
            } => (when_true, Some(when_false)),
            Self::OnlyWhen { term, .. } => (term, None),
        };
        [first].into_iter().chain(second)
    }

    fn is_a_conditional_negation(&self) -> bool {
        match self {
            Self::OneOf {
                when_true,
                when_false,
            } => when_true.negative != when_false.negative,
            Self::OnlyWhen { .. } => false,
        }
    }

    fn build(
        &self,
        rewriter: &Rewriter<'m>,
        select: Value<'m>,
        width: u32,
    ) -> (Term<'m>, Option<Value<'m>>) {
        let literal = |polarity| match polarity {
            true => select,
            false => rewriter.not(select),
        };
        let whole = |value, negative| Term {
            word: Word::whole(rewriter.api(), value),
            negative,
        };
        match self {
            Self::OnlyWhen {
                select: polarity,
                term,
            } => {
                let mask = rewriter.replicate(literal(*polarity), width);
                let value = rewriter.and(&[term.word.build(rewriter), mask]);
                (whole(value, term.negative), None)
            }
            Self::OneOf {
                when_true,
                when_false,
            } => {
                let [first, second] = [when_true, when_false].map(|term| term.word);
                let chosen = match first == second {
                    true => first.build(rewriter),
                    false => rewriter.mux(select, first.build(rewriter), second.build(rewriter)),
                };
                if !self.is_a_conditional_negation() {
                    return (whole(chosen, when_true.negative), None);
                }
                let negate = literal(when_true.negative);
                let value = rewriter.xor(&[chosen, rewriter.replicate(negate, width)]);
                (whole(value, false), Some(negate))
            }
        }
    }
}
