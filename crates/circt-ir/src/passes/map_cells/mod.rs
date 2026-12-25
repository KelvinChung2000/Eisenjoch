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
use build::Builder;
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
        if patterns.is_empty() {
            return Err(PassFailure::NoMultiplier {
                module: first.name().to_owned(),
            });
        }
        let mut declarations = Declarations::of(&design);
        for module in modules {
            rewrite_greedily(module, &[&SplitProduct { costs }])?;
            rewrite_module(module, |rewriter| {
                map_module(module, &patterns, costs, &mut declarations, rewriter);
            });
        }
        Ok(())
    }
}

fn map_module<'m>(
    module: HwModule<'m>,
    patterns: &[Pattern<'_>],
    costs: &dyn TargetCosts,
    declarations: &mut Declarations<'m>,
    rewriter: &mut Rewriter<'m>,
) {
    let api = rewriter.api();
    let design = match_cells::Design::new(api, Muxes::of(module));
    let cells = patterns.iter();
    let cells = cells.map(|pattern| Multiplier::of(pattern, &design));
    let cells: Vec<_> = cells.collect();
    let mut plan = Plan::new(&cells, patterns, costs, Slack::of(costs, module), design);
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
    let mut matcher = Matcher::new(patterns, design, sums);
    for anchor in &anchors {
        let (product, sum) = (anchor.product, anchor.sum.as_slice());
        let is_placed = matcher.place(anchor.cell, &anchor.name, product, sum);
        assert!(
            is_placed,
            "a cell computes every product that fits its ports"
        );
    }
    matcher.build(module, rewriter, declarations);
}
