use num_bigint::BigUint;

use crate::ffi::Api;
use crate::known_bits::constant;
use crate::operation::{Operation, Value};
use crate::rewrite::{Replacement, Rewriter, Root, TimedPattern};
use crate::target::{Sites, TargetCosts};
use crate::timing::Slack;
use crate::view::{OpKind, Predicate};

/// Comparisons of `b - a` with constants become comparisons of an existing
/// `a - b`, so that the second subtractor dies.
pub(super) struct MirroredDifference<'c> {
    pub(super) costs: &'c dyn TargetCosts,
}

/// An order comparison of `a` and `b` becomes the borrow of an existing `a - b`.
pub(super) struct BorrowComparison<'c> {
    pub(super) costs: &'c dyn TargetCosts,
}

struct Comparison<'m> {
    operation: Operation<'m>,
    predicate: Predicate,
    left: Value<'m>,
    right: Value<'m>,
}

impl<'m> Comparison<'m> {
    fn read(operation: Operation<'m>) -> Option<Self> {
        let OpKind::ICmp(predicate) = OpKind::read(operation)? else {
            return None;
        };
        let operands = operation.operands();
        Some(Self {
            operation,
            predicate,
            left: operands[0],
            right: operands[1],
        })
    }
}

fn subtraction<'m>(api: &'static Api, left: Value<'m>, right: Value<'m>) -> Option<Operation<'m>> {
    left.users(api)
        .find(|user| OpKind::read(*user) == Some(OpKind::Sub) && user.operands() == [left, right])
}

struct ConstantComparison<'m> {
    operation: Operation<'m>,
    predicate: Predicate,
    constant: BigUint,
}

impl ConstantComparison<'_> {
    /// The least value that is not below, for an order comparison.
    fn limit(&self) -> Option<BigUint> {
        match self.predicate {
            Predicate::Eq | Predicate::Ne => None,
            Predicate::Ult | Predicate::Uge => Some(self.constant.clone()),
            Predicate::Ule | Predicate::Ugt => Some(&self.constant + 1_u8),
            other => unreachable!("{other:?} is not a supported predicate"),
        }
    }

    /// Whether the comparison of the negated value takes two comparisons and a gate.
    fn splits(&self, width: u32) -> bool {
        let modulus = BigUint::from(1_u8) << width;
        self.limit()
            .is_some_and(|limit| limit > BigUint::from(1_u8) && limit < modulus)
    }
}

fn constant_comparisons(difference: Operation<'_>) -> Option<Vec<ConstantComparison<'_>>> {
    let value = difference.results()[0];
    let comparisons: Vec<_> = value
        .users(difference.api)
        .map(|user| {
            let comparison = Comparison::read(user)?;
            let supported = matches!(
                comparison.predicate,
                Predicate::Eq
                    | Predicate::Ne
                    | Predicate::Ult
                    | Predicate::Ule
                    | Predicate::Ugt
                    | Predicate::Uge
            );
            (supported && comparison.left == value).then_some(())?;
            Some(ConstantComparison {
                operation: comparison.operation,
                predicate: comparison.predicate,
                constant: constant(difference.api, comparison.right)?,
            })
        })
        .collect::<Option<_>>()?;
    (!comparisons.is_empty()).then_some(comparisons)
}

impl TimedPattern for MirroredDifference<'_> {
    fn roots(&self) -> &'static [Root] {
        &[Root::Sub]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
        slack: &Slack<'_, 'm>,
    ) -> Option<Vec<Replacement<'m>>> {
        let api = root.api;
        let &[left, right] = root.operands().as_slice() else {
            unreachable!("a verified subtraction has two operands");
        };
        let mirror = subtraction(api, right, left).filter(|mirror| *mirror != root)?;
        let comparisons = constant_comparisons(root)?;
        let mirror_dies_instead = constant_comparisons(mirror).is_some()
            && !borrow_comparisons(root).is_empty()
            && borrow_comparisons(mirror).is_empty();
        let width = left.width(api);
        let zero_test = self.costs.comparison_with_constant(width);
        if mirror_dies_instead || zero_test.sites >= self.costs.subtractor(width).sites {
            return None;
        }

        let difference = mirror.results()[0];
        let arrivals = comparisons.iter().map(|comparison| {
            let test = |predicate| {
                slack.comparison_with_constant(slack.arrival(difference), predicate, width)
            };
            let arrival = match comparison.limit() {
                Some(_) if comparison.splits(width) => {
                    slack.gates(&[test(Predicate::Eq), test(comparison.predicate)])
                }
                _ => test(Predicate::Eq),
            };
            (comparison.operation, arrival)
        });
        if !slack.allows(&arrivals.collect::<Vec<_>>()) {
            return None;
        }
        let replacements = comparisons.into_iter().map(|comparison| {
            rewriter.derive_from(&[comparison.operation, root]);
            Replacement {
                operation: comparison.operation,
                value: compare_negated(rewriter, difference, width, &comparison),
            }
        });
        Some(replacements.collect())
    }
}

fn compare_negated<'m>(
    rewriter: &Rewriter<'m>,
    difference: Value<'m>,
    width: u32,
    comparison: &ConstantComparison<'m>,
) -> Value<'m> {
    let modulus = BigUint::from(1_u8) << width;
    let constant = &comparison.constant;
    let compare = |predicate, constant: &BigUint| {
        rewriter.compare(predicate, difference, rewriter.constant(width, constant))
    };
    let above = |limit: &BigUint, negate: bool| {
        if *limit == BigUint::ZERO || *limit == modulus {
            let holds = (*limit == modulus) != negate;
            return rewriter.constant(1, &BigUint::from(u8::from(holds)));
        }
        let least = &modulus - limit;
        let is_one = *limit == BigUint::from(1_u8);
        match (negate, is_one) {
            (false, true) => compare(Predicate::Eq, &BigUint::ZERO),
            (true, true) => compare(Predicate::Ne, &BigUint::ZERO),
            (false, false) => rewriter.or(&[
                compare(Predicate::Eq, &BigUint::ZERO),
                compare(Predicate::Ugt, &least),
            ]),
            (true, false) => rewriter.and(&[
                compare(Predicate::Ne, &BigUint::ZERO),
                compare(Predicate::Ule, &least),
            ]),
        }
    };
    let negate = matches!(comparison.predicate, Predicate::Uge | Predicate::Ugt);
    match comparison.limit() {
        None => compare(comparison.predicate, &(&modulus - constant)),
        Some(limit) => above(&limit, negate),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Order {
    Below,
    NotBelow,
    Above,
    NotAbove,
}

impl Order {
    fn of(predicate: Predicate) -> Option<Self> {
        Some(match predicate {
            Predicate::Ult => Self::Below,
            Predicate::Uge => Self::NotBelow,
            Predicate::Ugt => Self::Above,
            Predicate::Ule => Self::NotAbove,
            _ => return None,
        })
    }

    fn swapped(self) -> Self {
        match self {
            Self::Below => Self::Above,
            Self::NotBelow => Self::NotAbove,
            Self::Above => Self::Below,
            Self::NotAbove => Self::NotBelow,
        }
    }

    fn is_the_borrow(self) -> bool {
        matches!(self, Self::Below | Self::NotBelow)
    }
}

fn order_comparisons(difference: Operation<'_>) -> Vec<(Operation<'_>, Order)> {
    let operands = difference.operands();
    operands[0]
        .users(difference.api)
        .filter_map(|user| {
            let comparison = Comparison::read(user)?;
            let order = Order::of(comparison.predicate)?;
            let compared = [comparison.left, comparison.right];
            if compared == [operands[0], operands[1]] {
                Some((user, order))
            } else if compared == [operands[1], operands[0]] {
                Some((user, order.swapped()))
            } else {
                None
            }
        })
        .collect()
}

fn borrow_comparisons(difference: Operation<'_>) -> Vec<(Operation<'_>, Order)> {
    let mut comparisons = order_comparisons(difference);
    comparisons.retain(|(_, order)| order.is_the_borrow());
    comparisons
}

impl TimedPattern for BorrowComparison<'_> {
    fn roots(&self) -> &'static [Root] {
        &[Root::Sub]
    }

    fn rewrite<'m>(
        &self,
        root: Operation<'m>,
        rewriter: &mut Rewriter<'m>,
        slack: &Slack<'_, 'm>,
    ) -> Option<Vec<Replacement<'m>>> {
        let api = root.api;
        let &[left, right] = root.operands().as_slice() else {
            unreachable!("a verified subtraction has two operands");
        };
        let comparisons = match subtraction(api, right, left) {
            Some(_) => borrow_comparisons(root),
            None => order_comparisons(root),
        };
        let width = left.width(api);
        let constant_operand = [left, right]
            .iter()
            .any(|operand| constant(api, *operand).is_some());
        let comparator = match constant_operand {
            true => self.costs.comparison_with_constant(width),
            false => self.costs.comparison(width),
        };
        let needs_zero_test = comparisons.iter().any(|(_, order)| !order.is_the_borrow());
        let zero_test = match needs_zero_test {
            true => self.costs.comparison_with_constant(width).sites,
            false => Sites(0),
        };
        let before =
            self.costs.subtractor(width).sites + comparator.sites * comparisons.len() as u64;
        if self.costs.subtractor(width + 1).sites + zero_test >= before {
            return None;
        }

        let difference = slack.sum(
            width + 1,
            &[left, right].map(|operand| slack.addend(operand)),
        );
        let borrow = slack.all_bits(difference);
        let is_zero = slack.comparison_with_constant(difference, Predicate::Eq, width);
        let arrivals = comparisons.iter().map(|(operation, order)| {
            let arrival = match order.is_the_borrow() {
                true => borrow,
                false => slack.gates(&[borrow, is_zero]),
            };
            (*operation, arrival)
        });
        let arrivals: Vec<_> = arrivals.chain([(root, difference)]).collect();
        if !slack.allows(&arrivals) {
            return None;
        }

        let origins: Vec<_> = comparisons
            .iter()
            .map(|(operation, _)| *operation)
            .collect();
        rewriter.derive_from(&[&[root], origins.as_slice()].concat());
        let [left, right] = [left, right].map(|operand| rewriter.zero_extend(operand, width + 1));
        let wide = rewriter.sub(left, right);
        let difference = rewriter.extract(wide, 0, width);
        let borrow = rewriter.extract(wide, width, 1);
        let mut replacements = vec![Replacement {
            operation: root,
            value: difference,
        }];
        for (operation, order) in comparisons {
            rewriter.derive_from(&[operation, root]);
            let compare_with_zero = |predicate| {
                let zero = rewriter.constant(width, &BigUint::ZERO);
                rewriter.compare(predicate, difference, zero)
            };
            let value = match order {
                Order::Below => borrow,
                Order::NotBelow => rewriter.not(borrow),
                Order::Above => {
                    rewriter.and(&[rewriter.not(borrow), compare_with_zero(Predicate::Ne)])
                }
                Order::NotAbove => rewriter.or(&[borrow, compare_with_zero(Predicate::Eq)]),
            };
            replacements.push(Replacement { operation, value });
        }
        Some(replacements)
    }
}
