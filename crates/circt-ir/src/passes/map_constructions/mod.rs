mod library;
mod nets;
mod operator;
mod read;
mod stand_in;

use std::collections::HashMap;
use std::sync::Arc;

use library::{Library, Placer};
use nets::Nets;
use operator::{Operator, Site};
use read::{requests, Request};

use crate::context::Context;
use crate::operation::Value;
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::target::TargetCosts;
use crate::technology::constructions::Constructions;
use crate::technology::Technology;
use crate::view::{Design, HwModule};
use crate::Circt;

/// Builds each sum and each order comparison that LUTs alone do not take from the cheapest
/// map file of the technology, which the LUT mapping of all of them shows.
#[derive(Clone)]
pub(super) struct MapConstructions {
    costs: Arc<dyn TargetCosts>,
    technology: Arc<Technology>,
}

impl Pass for MapConstructions {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "map-constructions";
    const SUMMARY: &'static str = "Build sums and comparisons from the cheapest map files";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let constructions = &self.technology.constructions;
        let plans = design.modules().map(|module| {
            let plan = Shared::of(constructions, module)?;
            Ok((module, plan))
        });
        let plans = plans.collect::<Result<Vec<_>, PassFailure>>()?;
        let sites = plans.iter().flat_map(|(_, plan)| plan);
        let keys: Vec<_> = sites.map(|shared| &shared.site.key).collect();
        if keys.is_empty() {
            return Ok(());
        }
        let circt = Circt {
            api: design.operation().api,
        };
        let context = Context::of(&circt, design.operation(), Arc::clone(&self.costs));
        let context = context.with_technology(Arc::clone(&self.technology));
        let mut library = Library::new(&context, &*self.costs, &self.technology)?;
        library.resolve(keys)?;
        let mut placer = Placer::new(&library, &design);
        for (module, plan) in &plans {
            rewrite_module(*module, |rewriter| place(rewriter, &mut placer, plan))?;
        }
        Ok(())
    }
}

/// An operator that stands for all ops with the same inputs.
struct Shared<'m> {
    site: Site<'m>,
    requests: Vec<Request<'m>>,
}

impl<'m> Shared<'m> {
    fn of(constructions: &Constructions, module: HwModule<'m>) -> Result<Vec<Self>, PassFailure> {
        let mut nets = Nets::new(module.operation().api);
        let mut places: HashMap<Operator, usize> = HashMap::new();
        let mut equal: Vec<Vec<Request<'m>>> = Vec::new();
        for request in requests(constructions, &mut nets, module) {
            let place = *places
                .entry(request.operator.clone())
                .or_insert(equal.len());
            if place == equal.len() {
                equal.push(Vec::new());
            }
            equal[place].push(request);
        }
        let shared = equal.into_iter().map(|requests| {
            let operator = requests[0].operator.clone();
            if constructions.operator(&operator.name).is_none() {
                return Err(PassFailure::NoConstruction {
                    module: module.name().to_owned(),
                    operator: operator.name,
                });
            }
            let outputs = requests.iter().map(|Request { root, output, .. }| {
                let width = root.results()[0].width(root.api);
                ((*output).to_owned(), width)
            });
            let mut outputs: Vec<_> = outputs.collect();
            outputs.sort();
            outputs.dedup();
            let site = Site::new(&nets, operator, outputs);
            Ok(Self { site, requests })
        });
        shared.collect()
    }
}

/// Makes all cells before it replaces the first op, because a cell can read the result of
/// another op.
fn place<'m>(
    rewriter: &mut Rewriter<'m>,
    placer: &mut Placer<'_, '_, 'm>,
    plan: &[Shared<'m>],
) -> Result<(), PassFailure> {
    let mut results = Vec::new();
    for (at, Shared { site, requests }) in plan.iter().enumerate() {
        let root = requests[0].root;
        rewriter.insert_before(root, root);
        let outputs = placer.place(rewriter, &format!("operator_{at}"), site);
        for request in requests {
            let mut names = site.key.outputs.iter();
            let output = names.position(|(name, _)| name == request.output);
            let output = outputs[output.expect("the operator has the outputs of all ops")];
            let value = match request.is_inverted {
                true => rewriter.not(output),
                false => output,
            };
            results.push((request.root.results()[0], value));
        }
    }
    replace(rewriter, &results)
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
