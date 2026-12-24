mod cancel;
mod differences;
mod distribute;
mod mux_of_sums;
mod sum;

use std::sync::Arc;

use crate::pass::{NoFixedPoint, Pass};
use crate::rewrite::rewrite_greedily;
use crate::target::TargetCosts;
use crate::view::HwModule;

#[derive(Clone)]
pub(super) struct ArithCombine {
    costs: Arc<dyn TargetCosts>,
}

impl Pass for ArithCombine {
    const NAME: &'static str = "arith-combine";
    const SUMMARY: &'static str =
        "Combine adders, multipliers and comparisons that can share logic";

    fn new(costs: Arc<dyn TargetCosts>) -> Self {
        Self { costs }
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), NoFixedPoint> {
        let costs = &*self.costs;
        rewrite_greedily(
            module,
            &[
                &cancel::CancelTerms,
                &distribute::FactorProducts { costs },
                &distribute::FactorShifts,
                &mux_of_sums::MuxOfSums { costs },
                &differences::MirroredDifference { costs },
            ],
        )?;
        rewrite_greedily(module, &[&differences::BorrowComparison { costs }])
    }
}
