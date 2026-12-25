mod cancel;
mod differences;
mod distribute;
mod mux_of_sums;
pub(super) mod sum;

pub(super) use distribute::FactorEveryProduct;

use std::sync::Arc;

use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::rewrite_within_slack;
use crate::target::TargetCosts;
use crate::view::HwModule;

#[derive(Clone)]
pub(super) struct ArithCombine {
    costs: Arc<dyn TargetCosts>,
}

impl Pass for ArithCombine {
    type Unit<'m> = HwModule<'m>;

    const NAME: &'static str = "arith-combine";
    const SUMMARY: &'static str =
        "Combine adders, multipliers and comparisons that can share logic";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
        })
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), PassFailure> {
        let costs = &*self.costs;
        rewrite_within_slack(
            module,
            costs,
            &[
                &cancel::CancelTerms,
                &distribute::FactorProducts { costs },
                &distribute::FactorShifts,
                &mux_of_sums::MuxOfSums { costs },
                &differences::MirroredDifference { costs },
            ],
        )?;
        rewrite_within_slack(module, costs, &[&differences::BorrowComparison { costs }])
    }
}
