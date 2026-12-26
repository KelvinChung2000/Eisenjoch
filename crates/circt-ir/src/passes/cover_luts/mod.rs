mod reader;
mod writer;

use std::sync::Arc;

use rayon::prelude::*;

use crate::cell::Declarations;
use crate::logic::Cover;
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::target::{Picoseconds, TargetCosts};
use crate::technology::Technology;
use crate::timing::{Boundaries, TimedCells};
use crate::view::{Design, HwModule, OpKind};
pub(super) use reader::is_within;
use reader::{Logic, Reader};

/// The LUTs of a module and its slowest paths.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mapped {
    pub(crate) lut_area: u32,
    pub(crate) to_outputs: Picoseconds,
    /// With the setup time of the cell at the end.
    pub(crate) to_cells: Picoseconds,
}

/// Covers the logic of each module and leaves it as it is.
pub(crate) fn mapped(
    costs: &dyn TargetCosts,
    technology: &Technology,
    declarations: &Declarations<'_>,
    modules: &[HwModule<'_>],
) -> Result<Vec<Mapped>, PassFailure> {
    let library = technology.luts();
    let cells = TimedCells {
        technology,
        declarations,
    };
    let logics = modules.iter().map(|module| {
        let boundaries = Boundaries::of(costs, cells, *module);
        Logic::read(*module, &boundaries, technology.narrow_arithmetic, library)
    });
    let logics = logics.collect::<Result<Vec<_>, _>>()?;
    let networks: Vec<_> = logics.iter().map(|logic| &logic.network).collect();
    let covers = networks.par_iter().map(|network| network.mapped(library));
    let covers: Vec<_> = covers.collect();
    Ok(logics
        .iter()
        .zip(&covers)
        .map(|(logic, cover)| slowest_paths(logic, cover))
        .collect())
}

fn slowest_paths(logic: &Logic<'_>, cover: &Cover) -> Mapped {
    let mut mapped = Mapped {
        lut_area: cover.cost.area,
        to_outputs: Picoseconds(0),
        to_cells: Picoseconds(0),
    };
    let mut settled = cover.settled.iter();
    for Reader { operation, operand } in &logic.readers {
        let width = operation.operands()[*operand].width(operation.api) as usize;
        let latest = settled.by_ref().take(width).max();
        let slowest = match OpKind::read(*operation) {
            Some(OpKind::Output) => &mut mapped.to_outputs,
            _ => &mut mapped.to_cells,
        };
        *slowest = (*slowest).max(latest.copied().unwrap_or_default());
    }
    mapped
}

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
        let cells = TimedCells {
            technology: &self.technology,
            declarations: &Declarations::of(&design),
        };
        for module in design.modules() {
            let boundaries = Boundaries::of(&*self.costs, cells, module);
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
