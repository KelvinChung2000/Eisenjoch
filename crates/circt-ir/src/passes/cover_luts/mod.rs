mod reader;
mod writer;

use std::sync::Arc;

use crate::logic::Cover;
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::target::TargetCosts;
use crate::timing::Boundaries;
use crate::view::HwModule;
use reader::Logic;

/// Covers the logic of a module with the LUTs of the target, each a `comb.truth_table`. Other
/// ops stay as they are, and their operands and results bound the logic.
#[derive(Clone)]
pub(super) struct CoverLuts {
    costs: Arc<dyn TargetCosts>,
}

impl Pass for CoverLuts {
    type Unit<'m> = HwModule<'m>;

    const NAME: &'static str = "cover-luts";
    const SUMMARY: &'static str = "Cover logic with the LUTs of the target";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
        })
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), PassFailure> {
        let library = self.costs.luts();
        let boundaries = Boundaries::of(&*self.costs, module);
        let logic = Logic::read(
            module,
            &boundaries,
            self.costs.narrow_arithmetic(),
            &library,
        )?;
        let cover = Cover::of(&logic.network, &library);
        writer::write(module, &logic, &cover);
        Ok(())
    }
}
