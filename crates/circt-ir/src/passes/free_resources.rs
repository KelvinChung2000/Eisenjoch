use std::collections::HashMap;

use crate::estimate::blocks_of_products;
use crate::pass::PassFailure;
use crate::target::{Resources, Sites, TargetCosts};
use crate::view::{Design, HwModule};

/// The LUT sites with a memory and the blocks of a device, less those that a design takes.
/// Each module records what its memories take, because `techmap` replaces the cells that
/// show it. The products of a design show the blocks that they get.
pub(super) struct FreeResources<'m> {
    instances: HashMap<&'m str, u64>,
    free: Resources,
}

impl<'m> FreeResources<'m> {
    pub(super) fn of(design: &Design<'m>, costs: &dyn TargetCosts) -> Result<Self, PassFailure> {
        let counts = design.instance_counts()?;
        let taken = counts.iter().map(|(module, instances)| {
            let products = Resources {
                sites: Sites(0),
                blocks: blocks_of_products(costs, *module),
            };
            (module.memory_resources() + products) * *instances
        });
        let taken: Resources = taken.sum();
        let instances = counts.into_iter();
        Ok(Self {
            instances: instances
                .map(|(module, count)| (HwModule::name(&module), count))
                .collect(),
            free: costs.device().for_memories().saturating_sub(taken),
        })
    }

    /// What is free for one instance of a module, where all instances get as much.
    pub(super) fn in_each(&self, module: HwModule<'m>) -> Resources {
        self.free / self.instances[module.name()]
    }

    /// Gives `resources` to each instance of a module.
    pub(super) fn take(&mut self, module: HwModule<'m>, resources: Resources) {
        assert!(resources.fit_in(self.in_each(module)));
        if resources != Resources::default() {
            let all = resources * self.instances[module.name()];
            self.free = self.free.saturating_sub(all);
            module.set_memory_resources(module.memory_resources() + resources);
        }
    }
}
