mod reader;
mod writer;

use std::sync::Arc;

use crate::cell::Declarations;
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::target::TargetCosts;
use crate::technology::Technology;
use crate::timing::Boundaries;
use crate::view::Design;
pub(super) use reader::is_within;
use reader::Logic;

/// Covers the logic of a module with the LUTs of the technology, each a `comb.truth_table`. Other
/// ops stay as they are, and their operands and results bound the logic.
#[derive(Clone)]
pub(super) struct CoverLuts {
    costs: Arc<dyn TargetCosts>,
    technology: Arc<Technology>,
}

impl Pass for CoverLuts {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "cover-luts";
    const SUMMARY: &'static str = "Cover logic with the LUTs of the technology";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let library = self.technology.luts();
        let declarations = Declarations::of(&design);
        for module in design.modules() {
            let boundaries = Boundaries::of(&*self.costs, &self.technology, &declarations, module);
            let logic = Logic::read(
                module,
                &boundaries,
                self.technology.narrow_arithmetic,
                library,
            )?;
            let cover = logic.network.mapped(library);
            writer::write(module, &logic, &cover);
        }
        Ok(())
    }
}
