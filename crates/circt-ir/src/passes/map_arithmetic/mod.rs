mod addends;
mod chain;
mod mapper;
mod net;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use mapper::Mapper;
use net::Net;

use super::arith_combine::sum::Sum;
use super::cover_luts::is_within;
use crate::cell::Declarations;
use crate::demanded_bits::DemandedBits;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::technology::Technology;
use crate::view::{Design, HwModule, OpKind, Predicate};
use crate::word::Word;

/// Maps the sums, differences and order comparisons that are too wide for LUTs to the
/// `$alu` and `$lcu` cells of Yosys. The cells have only the bits that need a carry.
/// The propagate and generate functions of an `$lcu` stay logic.
#[derive(Clone)]
pub(super) struct MapArithmetic {
    technology: Arc<Technology>,
}

impl Pass for MapArithmetic {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "map-arithmetic";
    const SUMMARY: &'static str = "Turn wide sums and comparisons into $alu and $lcu cells";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let mut declarations = Declarations::of(&design);
        for module in design.modules() {
            rewrite_module(module, |rewriter| {
                self.map(module, rewriter, &mut declarations)
            })?;
        }
        Ok(())
    }
}

impl MapArithmetic {
    /// Makes all cells before it replaces the first op, because a cell can read the
    /// result of another op.
    fn map<'m>(
        &self,
        module: HwModule<'m>,
        rewriter: &mut Rewriter<'m>,
        declarations: &mut Declarations<'m>,
    ) -> Result<(), PassFailure> {
        let api = rewriter.api();
        let narrow = self.technology.narrow_arithmetic;
        let demanded = DemandedBits::of(module);
        let mut sums = Vec::new();
        let mut comparisons = Vec::new();
        for operation in module.operation().body() {
            match OpKind::read(operation) {
                Some(OpKind::Add | OpKind::Sub) if !is_within(narrow.sum, operation) => {
                    sums.extend(Sum::read(api, Word::whole(api, operation.results()[0])));
                }
                Some(OpKind::ICmp(predicate)) if !is_within(narrow.comparison, operation) => {
                    comparisons.extend(Comparison::of(operation, predicate));
                }
                _ => {}
            }
        }
        let nested = sums.iter().flat_map(|sum| &sum.nested);
        let nested: HashSet<_> = nested.map(|operation| operation.results()[0]).collect();

        let mut mapper = Mapper::new(&self.technology, declarations);
        let mut results = Vec::new();
        for Sum { root, terms, .. } in sums {
            let result = root.results()[0];
            let width = demanded.width(result) as usize;
            if nested.contains(&result) || width == 0 {
                continue;
            }
            rewriter.insert_before(root, root);
            let mut nets = mapper.sum(rewriter, &terms, width);
            nets.resize(result.width(api) as usize, Net::Constant(false));
            results.push((result, net::word(rewriter, &nets)));
        }
        for comparison in comparisons {
            let result = comparison.operation.results()[0];
            if demanded.width(result) > 0 {
                rewriter.insert_before(comparison.operation, comparison.operation);
                let net = mapper.comparison(rewriter, &comparison);
                results.push((result, net::word(rewriter, &[net])));
            }
        }
        replace(rewriter, &results)
    }
}

/// Whether `large` is at least `small`, or the opposite.
struct Comparison<'m> {
    operation: Operation<'m>,
    large: Value<'m>,
    small: Value<'m>,
    is_signed: bool,
    is_inverted: bool,
}

impl<'m> Comparison<'m> {
    /// Returns `None` for a test for equality.
    fn of(operation: Operation<'m>, predicate: Predicate) -> Option<Self> {
        let (is_swapped, is_signed, is_inverted) = match predicate {
            Predicate::Uge => (false, false, false),
            Predicate::Ult => (false, false, true),
            Predicate::Ule => (true, false, false),
            Predicate::Ugt => (true, false, true),
            Predicate::Sge => (false, true, false),
            Predicate::Slt => (false, true, true),
            Predicate::Sle => (true, true, false),
            Predicate::Sgt => (true, true, true),
            Predicate::Eq
            | Predicate::Ne
            | Predicate::CaseEq
            | Predicate::CaseNe
            | Predicate::WildcardEq
            | Predicate::WildcardNe => return None,
        };
        let &[left, right] = operation.operands().as_slice() else {
            unreachable!("a verified comparison has two operands")
        };
        let (large, small) = match is_swapped {
            true => (right, left),
            false => (left, right),
        };
        Some(Self {
            operation,
            large,
            small,
            is_signed,
            is_inverted,
        })
    }
}

/// Replaces each result by its new value, which can be another one of the results.
fn replace<'m>(
    rewriter: &mut Rewriter<'m>,
    results: &[(Value<'m>, Value<'m>)],
) -> Result<(), PassFailure> {
    let new: HashMap<_, _> = results.iter().copied().collect();
    let last = |first: Value<'m>| {
        let next = |value: &Value<'m>| new.get(value).copied();
        let mut values = std::iter::successors(Some(first), next).take(results.len() + 1);
        values
            .find(|value| !new.contains_key(value))
            .ok_or(PassFailure::CombinationalLoop)
    };
    let replacements = results.iter();
    let replacements = replacements.map(|(result, value)| Ok((*result, last(*value)?)));
    let replacements = replacements.collect::<Result<Vec<_>, PassFailure>>()?;
    for (result, value) in replacements {
        let operation = result.defining_operation(rewriter.api());
        let operation = operation.expect("an op has the result");
        unsafe { rewriter.replace(operation, value) };
    }
    Ok(())
}
