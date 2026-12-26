mod build;
mod multiplier;
mod plan;
pub(crate) mod split;

use std::sync::Arc;

use super::allocate_dsps::SplitProduct;
use super::match_cells::{self, Matcher, Pattern};
use super::pins::Muxes;
use crate::cell::Declarations;
use crate::description::operator::Operator;
use crate::description::{Description, DescriptionError};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_greedily, rewrite_module, Rewriter};
use crate::target::{Dsp, TargetCosts};
use crate::technology::Technology;
use crate::timing::Slack;
use crate::view::{Design, HwModule, OpKind};
use build::Builder;
use multiplier::{dsp_of, Adder};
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
        let descriptions = self.technology.cells.operators(api, &self.costs);
        let descriptions = descriptions.map_err(crate::Error::from)?;
        if !descriptions.iter().any(Description::multiplies) {
            return Err(PassFailure::NoMultiplier {
                module: first.name().to_owned(),
            });
        }
        let mut all = Pattern::all(descriptions, costs.device());
        let patterns = costs.dsps().iter().map(|dsp| {
            let place = all.iter().position(|pattern| {
                pattern.description.name == dsp.cell && pattern.shape == dsp.shape
            });
            let place = place.ok_or_else(|| PassFailure::ForeignCosts {
                cell: dsp.cell.clone(),
            });
            place.map(|place| all.swap_remove(place))
        });
        let patterns = patterns.collect::<Result<Vec<_>, _>>()?;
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

/// The laws of the cells of `technology` that multiply and that the device has. The Verilog
/// text of `module` does not matter.
pub(crate) fn laws_of_dsps(
    technology: &Technology,
    costs: &Arc<dyn TargetCosts>,
    module: HwModule<'_>,
) -> Result<Vec<Dsp>, DescriptionError> {
    let api = module.operation().api;
    let descriptions = technology.cells.operators(api, costs)?;
    let design = match_cells::Design::new(api, Muxes::of(module));
    let patterns = Pattern::all(descriptions, costs.device()).into_iter();
    let patterns = patterns.filter(|pattern| pattern.operator() == Some(Operator::Mul));
    Ok(patterns.map(|pattern| dsp_of(&pattern, &design)).collect())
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
    let adders: Vec<_> = patterns.iter().map(Adder::of).collect();
    let mut plan = Plan::new(&adders, patterns, costs, Slack::of(costs, module), design);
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
    matcher.build(module, rewriter, declarations, costs.device());
}
