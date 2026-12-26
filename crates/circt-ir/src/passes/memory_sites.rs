use std::collections::HashMap;

use crate::pass::PassFailure;
use crate::target::{Device, Sites};
use crate::view::{Design, HwModule};

/// The LUT sites of a device that can hold a memory, less those that a design takes. Each
/// module records what it takes, because `techmap` replaces the cells that show it.
pub(super) struct MemorySites<'m> {
    instances: HashMap<&'m str, u64>,
    free: u64,
}

impl<'m> MemorySites<'m> {
    pub(super) fn of(design: &Design<'m>, device: &Device) -> Result<Self, PassFailure> {
        let counts = design.instance_counts()?;
        let taken = counts.iter();
        let taken: u64 = taken
            .map(|(module, instances)| module.memory_sites() * instances)
            .sum();
        let Sites(all) = device.memory_sites();
        let instances = counts.into_iter();
        Ok(Self {
            instances: instances
                .map(|(module, count)| (HwModule::name(&module), count))
                .collect(),
            free: all.saturating_sub(taken),
        })
    }

    /// The free sites for one instance of a module, where all instances get as many.
    pub(super) fn free_in(&self, module: HwModule<'m>) -> f64 {
        (self.free / self.instances[module.name()]) as f64
    }

    /// Gives `sites` to each instance of a module.
    pub(super) fn take(&mut self, module: HwModule<'m>, sites: f64) {
        assert!(sites <= self.free_in(module));
        let sites = sites.ceil() as u64;
        if sites > 0 {
            self.free -= sites * self.instances[module.name()];
            module.set_memory_sites(module.memory_sites() + sites);
        }
    }
}
