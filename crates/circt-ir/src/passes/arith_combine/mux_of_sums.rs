use std::collections::HashSet;

use num_bigint::BigUint;

use super::sum::{adders, build_sum, sum_arrival, terms, Term};
use crate::known_bits::constant;
use crate::operation::{Operation, Value};
use crate::rewrite::{Replacement, Rewriter, Root, TimedPattern};
use crate::target::{Picoseconds, Sites, TargetCosts};
use crate::timing::Timing;
use crate::view::OpKind;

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
        timing: &Timing<'m>,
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
        if merged.sites(self.costs, width) >= self.sites(&arms, width) {
            return None;
        }
        let arrival = merged.arrival(self.costs, timing, select, width);
        if !timing.allows(root, arrival) {
            return None;
        }

        rewriter.derive_from(&[&[root], origins.as_slice()].concat());
        Some(vec![Replacement {
            operation: root,
            value: merged.build(rewriter, select, width),
        }])
    }
}

impl MuxOfSums<'_> {
    fn sites(&self, arms: &[Arm<'_>; 2], width: u32) -> Sites {
        let dying = arms.iter().map(|arm| arm.dying_adders).sum::<usize>() as u64;
        self.costs.adder(width).sites * dying + self.costs.mux(width).sites
    }
}

struct Arm<'m> {
    value: Value<'m>,
    terms: Vec<Term<'m>>,
    origin: Option<Operation<'m>>,
    dying_adders: usize,
}

impl<'m> Arm<'m> {
    fn read(root: Operation<'m>, value: Value<'m>) -> Self {
        let source = value.defining_operation(root.api);
        let sum = source.and_then(|source| Some((source, terms(source)?)));
        let dies = value.has_one_use(root.api);
        Self {
            value,
            origin: sum.as_ref().map(|(source, _)| *source),
            dying_adders: match &sum {
                Some((_, terms)) if dies => adders(terms),
                _ => 0,
            },
            terms: sum.map_or_else(
                || {
                    vec![Term {
                        value,
                        negative: false,
                    }]
                },
                |(_, terms)| terms,
            ),
        }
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
        costs.adder(width).sites * adders as u64 + costs.mux(width).sites * muxes as u64
    }

    fn arrival(
        &self,
        costs: &dyn TargetCosts,
        timing: &Timing<'m>,
        select: Value<'m>,
        width: u32,
    ) -> Picoseconds {
        let common = self.common.iter();
        let common = common.map(|term| (timing.arrival(term.value), term.negative));
        let choices = self.choices.iter().map(|choice| {
            let negated = choice.is_a_conditional_negation();
            let gate = costs.gates(width, 1).delay.total();
            match choice {
                Choice::OneOf {
                    when_true,
                    when_false,
                } => {
                    let [first, second] = [when_true, when_false].map(|term| term.value);
                    let data = timing.arrival(first).max(timing.arrival(second));
                    let chosen = match first == second {
                        true => data,
                        false => {
                            data.max(timing.arrival(select)) + costs.choices(width, 1).delay.total()
                        }
                    };
                    match negated {
                        true => (chosen.max(timing.arrival(select)) + gate, false),
                        false => (chosen, when_true.negative),
                    }
                }
                Choice::OnlyWhen { term, .. } => {
                    let latest = timing.arrival(term.value).max(timing.arrival(select));
                    (latest + gate, term.negative)
                }
            }
        });
        let mut arrivals: Vec<_> = common.chain(choices).collect();
        let negates = self.choices.iter().any(Choice::is_a_conditional_negation);
        if negates && arrivals.len() == 1 {
            arrivals.push((timing.arrival(select), false));
        }
        sum_arrival(costs, width, &arrivals)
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
        let value = constant(rewriter.api(), term.value)?;
        Some((term, value))
    });
    match fixed {
        Some((term, value)) => {
            let step = match term.negative {
                true => (BigUint::from(1_u8) << width) - 1_u8,
                false => BigUint::from(1_u8),
            };
            let with_carry = rewriter.constant(width, &(value + step));
            term.value = rewriter.mux(carry, with_carry, term.value);
        }
        None => terms.push(Term {
            value: rewriter.zero_extend(carry, width),
            negative: false,
        }),
    }
}

impl<'m> Choice<'m> {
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
        match self {
            Self::OnlyWhen {
                select: polarity,
                term,
            } => {
                let mask = rewriter.replicate(literal(*polarity), width);
                let value = rewriter.and(&[term.value, mask]);
                (Term { value, ..*term }, None)
            }
            Self::OneOf {
                when_true,
                when_false,
            } => {
                let chosen = match when_true.value == when_false.value {
                    true => when_true.value,
                    false => rewriter.mux(select, when_true.value, when_false.value),
                };
                if !self.is_a_conditional_negation() {
                    let value = chosen;
                    return (
                        Term {
                            value,
                            ..*when_true
                        },
                        None,
                    );
                }
                let negate = literal(when_true.negative);
                let term = Term {
                    value: rewriter.xor(&[chosen, rewriter.replicate(negate, width)]),
                    negative: false,
                };
                (term, Some(negate))
            }
        }
    }
}
