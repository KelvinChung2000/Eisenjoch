mod addends;
mod adder;
mod chain;
mod mapper;
mod net;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use adder::Adder;
use chain::Chain;
use mapper::Mapper;
use net::Net;

use super::arith_combine::sum::Sum;
use super::cover_luts::is_within;
use super::match_cells::Pattern;
use crate::cell::Declarations;
use crate::context::Context;
use crate::demanded_bits::DemandedBits;
use crate::description::operator::Operator;
use crate::description::Description;
use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::target::{OperandLimit, TargetCosts};
use crate::technology::Technology;
use crate::view::{Design, HwModule, OpKind, Predicate};
use crate::wiring::Bit;
use crate::word::Word;
use crate::Circt;

/// Maps the sums, differences and order comparisons that are too wide for LUTs to chains
/// of a described cell that adds. A chain has only the places that need a carry. The
/// functions that bring several operands or places to one place stay logic.
#[derive(Clone)]
pub(super) struct MapArithmetic {
    costs: Arc<dyn TargetCosts>,
    technology: Arc<Technology>,
}

impl Pass for MapArithmetic {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "map-arithmetic";
    const SUMMARY: &'static str =
        "Map wide sums and comparisons to the carry chains that the technology describes";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let api = design.operation().api;
        let descriptions = self.technology.cells.operators(api, &self.costs);
        let descriptions = descriptions.map_err(crate::Error::from)?;
        let device = self.costs.device();
        let mut patterns = Pattern::all(descriptions, device);
        patterns.retain(|pattern| pattern.operator() == Some(Operator::Add));
        let is_foreign =
            |cell: &&Description| cell.chain.is_some() && device.chain_length(&cell.name).is_none();
        let mut cells = patterns.iter().map(|pattern| pattern.description);
        if let Some(cell) = cells.find(is_foreign) {
            return Err(PassFailure::ForeignTechnology {
                cell: cell.name.clone(),
            });
        }
        let circt = Circt { api };
        let context = Context::new(&circt, Arc::clone(&self.costs));
        let mut adder = Adder::find(&context, &patterns, device);
        let mut declarations = Declarations::of(&design);
        for module in design.modules() {
            rewrite_module(module, |rewriter| {
                self.map(
                    module,
                    rewriter,
                    descriptions,
                    adder.as_mut(),
                    &mut declarations,
                )
            })?;
        }
        Ok(())
    }
}

impl MapArithmetic {
    fn no_adder(&self, module: HwModule<'_>, descriptions: &[Description]) -> PassFailure {
        let module = module.name().to_owned();
        let device = self.costs.device();
        let missing = descriptions.iter().filter(|cell| cell.adds());
        let mut missing = missing.filter_map(|cell| Some((cell, device.missing(&cell.name)?)));
        match missing.next() {
            Some((cell, missing)) => PassFailure::NoAdderBel {
                module,
                cell: cell.name.clone(),
                bels: missing.bels(),
            },
            None => PassFailure::NoAdder { module },
        }
    }

    /// Makes all cells before it replaces the first op, because a cell can read the
    /// result of another op.
    fn map<'m>(
        &self,
        module: HwModule<'m>,
        rewriter: &mut Rewriter<'m>,
        descriptions: &[Description],
        adder: Option<&mut Adder<'_>>,
        declarations: &mut Declarations<'m>,
    ) -> Result<(), PassFailure> {
        let api = rewriter.api();
        let demanded = DemandedBits::of(module);
        let mut sums = Vec::new();
        let mut comparisons = Vec::new();
        for operation in module.operation().body() {
            match OpKind::read(operation) {
                Some(OpKind::Add | OpKind::Sub) if !is_within(OperandLimit::SUM, operation) => {
                    sums.extend(Sum::read(api, Word::whole(api, operation.results()[0])));
                }
                Some(OpKind::ICmp(predicate))
                    if !is_within(OperandLimit::COMPARISON, operation) =>
                {
                    comparisons.extend(Comparison::of(operation, predicate));
                }
                _ => {}
            }
        }
        if sums.is_empty() && comparisons.is_empty() {
            return Ok(());
        }
        let adder = adder.ok_or_else(|| self.no_adder(module, descriptions))?;
        let nested = sums.iter().flat_map(|sum| &sum.nested);
        let nested: HashSet<_> = nested.map(|operation| operation.results()[0]).collect();

        let mut mapper = Mapper::new(&self.technology, adder, declarations, api, &comparisons);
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

    /// The chain with a carry out if `large` is at least `small` as an unsigned number.
    fn chain(&self, api: &'static Api) -> Chain<'m> {
        let nets = |value| -> Vec<_> {
            let nets = Bit::all(api, value).map(|bit| Net::behind(api, bit));
            nets.collect()
        };
        Chain::at_least(&nets(self.large), &nets(self.small))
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
