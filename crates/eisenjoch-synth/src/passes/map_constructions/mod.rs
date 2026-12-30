mod library;
mod nets;
mod operator;
mod read;
mod stand_in;

use std::collections::HashMap;
use std::sync::Arc;

use library::{Form, Library, Placer};
use nets::Nets;
use operator::{Operator, Site};
use read::{requests, Request};

use crate::cell::Declarations;
use crate::context::Context;
use crate::operation::Value;
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::target::{Picoseconds, TargetCosts};
use crate::technology::constructions::Constructions;
use crate::technology::{NetKind, Technology};
use crate::timing::{Slack, TimedCells};
use crate::view::{Design, HwModule};
use crate::Circt;

/// Builds each sum and each order comparison that LUTs alone do not take from a map file of
/// the technology. The LUT mapping of all of them shows the smallest and the fastest one. The
/// fastest one is for the operators on paths that the smallest one makes too slow.
#[derive(Clone)]
pub(super) struct MapConstructions {
    costs: Arc<dyn TargetCosts>,
    technology: Arc<Technology>,
}

impl Pass for MapConstructions {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "map-constructions";
    const SUMMARY: &'static str =
        "Build sums and comparisons from the map files that their paths need";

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
        let forms = plans.iter();
        let forms = forms.map(|(module, plan)| self.forms(&design, *module, &library, plan));
        let forms = forms.collect::<Result<Vec<_>, _>>()?;
        let mut placer = Placer::new(&library, &design);
        for ((module, plan), forms) in plans.iter().zip(&forms) {
            rewrite_module(*module, |rewriter| {
                place(rewriter, &mut placer, plan, forms)
            })?;
        }
        Ok(())
    }
}

impl MapConstructions {
    /// Decides from the inputs to the outputs, because each smallest form takes slack from the
    /// operators behind it.
    fn forms<'m>(
        &self,
        design: &Design<'m>,
        module: HwModule<'m>,
        library: &Library<'_>,
        plan: &[Shared<'m>],
    ) -> Result<Vec<Form>, PassFailure> {
        let mut forms = vec![Form::Smallest; plan.len()];
        let saving = |at: &usize| library.saving(&plan[*at].site.key);
        let mut open: Vec<_> = (0..plan.len()).collect();
        open.retain(|at| saving(at) > Picoseconds(0));
        if open.is_empty() {
            return Ok(forms);
        }
        let cells = TimedCells {
            nets: NetKind::Operator,
            technology: &self.technology,
            declarations: &Declarations::of(design),
        };
        let mut slack = Slack::with_cells(&*self.costs, module, cells.outputs(module)?);
        let roots = |at: usize| plan[at].requests.iter().map(|request| request.root);
        open.sort_by_key(|at| {
            let values = roots(*at).map(|root| slack.values_before(root.results()[0]));
            values.max()
        });
        for at in open {
            if !slack.delay(&roots(at).collect::<Vec<_>>(), saving(&at)) {
                forms[at] = Form::Fastest;
            }
        }
        Ok(forms)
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
    forms: &[Form],
) -> Result<(), PassFailure> {
    let mut results = Vec::new();
    for (at, (Shared { site, requests }, form)) in plan.iter().zip(forms).enumerate() {
        let root = requests[0].root;
        rewriter.insert_before(root, root);
        let outputs = placer.place(rewriter, &format!("operator_{at}"), site, *form);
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
