mod build;
mod multiplier;
mod plan;
mod split;

use std::sync::Arc;

use super::allocate_dsps::SplitProduct;
use super::match_cells::{self, Matcher, Pattern};
use super::pins::Muxes;
use crate::cell::Declarations;
use crate::description::operator::Operator;
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_greedily, rewrite_module, Rewriter};
use crate::target::TargetCosts;
use crate::technology::Technology;
use crate::timing::Slack;
use crate::view::{Design, HwModule, OpKind};
use build::{Anchor, Builder};
use multiplier::Multiplier;
use plan::Plan;

/// Makes generic cells of the technology for the products that are worth one, and takes
/// the operators and the registers around them in. LUTs compute the other products.
#[derive(Clone)]
pub(super) struct MapCells {
    costs: Arc<dyn TargetCosts>,
    technology: Arc<Technology>,
}

impl Pass for MapCells {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "map-cells";
    const SUMMARY: &'static str =
        "Map operators to the generic cells that the technology describes";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let costs = &*self.costs;
        let modules = design.modules().filter(|module| {
            let mut body = module.operation().body();
            body.any(|operation| OpKind::read(operation) == Some(OpKind::Mul))
        });
        let modules: Vec<_> = modules.collect();
        let Some(first) = modules.first() else {
            return Ok(());
        };
        let api = first.operation().api;
        let descriptions = self.technology.descriptions.read(api, &self.costs);
        let descriptions = descriptions.map_err(crate::Error::from)?;
        let patterns = descriptions.iter().flat_map(|description| {
            let shapes = 0..description.shapes.len();
            shapes.filter_map(|shape| Pattern::new(description, shape))
        });
        let patterns = patterns.filter(|pattern| pattern.operator == Operator::Mul);
        let patterns: Vec<_> = patterns.collect();
        let pattern = match patterns.as_slice() {
            [pattern] => pattern,
            [] => {
                return Err(PassFailure::NoMultiplier {
                    module: first.name().to_owned(),
                })
            }
            [first, second, ..] => {
                return Err(PassFailure::SeveralMultipliers {
                    cells: [first, second].map(|pattern| pattern.description.name.clone()),
                })
            }
        };
        let mut declarations = Declarations::of(&design);
        for module in modules {
            rewrite_greedily(module, &[&SplitProduct { costs }])?;
            rewrite_module(module, |rewriter| {
                map_module(module, pattern, costs, &mut declarations, rewriter);
            });
        }
        Ok(())
    }
}

fn map_module<'m>(
    module: HwModule<'m>,
    pattern: &Pattern<'_>,
    costs: &dyn TargetCosts,
    declarations: &mut Declarations<'m>,
    rewriter: &mut Rewriter<'m>,
) {
    let api = rewriter.api();
    let design = match_cells::Design::new(api, Muxes::of(module));
    let cell = Multiplier::of(pattern, &design);
    let mut plan = Plan::new(&cell, pattern, costs, Slack::of(costs, module), design);
    let body: Vec<_> = module.operation().body().collect();
    for operation in &body {
        if OpKind::read(*operation) == Some(OpKind::Mul) {
            plan.multiply(*operation);
        }
    }
    for operation in &body {
        if let Some(OpKind::Add | OpKind::Sub) = OpKind::read(*operation) {
            plan.add(*operation);
        }
    }
    let anchors = Builder::new(&plan, costs, rewriter).build(module);

    let design = match_cells::Design::new(api, Muxes::of(module));
    let sums = anchors.iter().filter_map(|anchor| anchor.sum);
    let mut matcher = Matcher::new(pattern, design, sums);
    for Anchor { product, sum, name } in &anchors {
        let is_placed = matcher.place(name, *product, sum.as_slice());
        assert!(
            is_placed,
            "a cell computes every product that fits its ports"
        );
    }
    matcher.build(module, rewriter, declarations);
}
