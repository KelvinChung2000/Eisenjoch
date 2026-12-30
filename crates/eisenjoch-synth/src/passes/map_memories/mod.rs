mod absorb;
mod cells;
mod contents;
pub(super) mod logic;
pub(super) mod model;
pub(super) mod registers;
mod search;
pub(super) mod share;

use std::cmp::Reverse;
use std::collections::HashSet;
use std::ops::Add;
use std::sync::Arc;

use num_bigint::BigUint;

use super::nets::Nets;
use super::pins::Muxes;
use crate::cell::Declarations;
use crate::description::memory::Batch;
use crate::estimate::DesignResources;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::target::{Blocks, Resources, TargetCosts};
use crate::technology::Technology;
use crate::view::{Constant, Design, HwModule, Memory, OpKind, Register, Reset};
use crate::wiring::Bit;
use absorb::Absorber;
use cells::Builder;
pub(super) use cells::{record, Outputs};
use logic::Logic;
use model::{bits_of, MemoryModel, Word, NEVER};
use search::{Plan, Search};
use share::Sharer;

/// Makes the generic memory cells of the technology that cost the least, and takes the
/// registers behind or in front of a read into them. A memory that costs less in
/// registers stays as it is.
#[derive(Clone)]
pub(super) struct MapMemories {
    costs: Arc<dyn TargetCosts>,
    technology: Arc<Technology>,
}

impl Pass for MapMemories {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "map-memories";
    const SUMMARY: &'static str = "Map memories to the generic memory cells of the technology";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let mut modules = design.modules();
        let cells = &self.technology.cells;
        if !cells.have_memories() {
            return match modules.find_map(first_empty_memory) {
                Some((module, memory)) => Err(PassFailure::NoMemories { module, memory }),
                None => Ok(()),
            };
        }
        if !modules.any(has_memories) {
            return Ok(());
        }
        let batches = cells.memories(&*self.costs);
        let mut resources = DesignResources::of_memories(&design, &*self.costs)?;
        let modules = design.modules();
        let modules = modules.filter(|module| has_memories(*module));
        let modules = modules.map(ModuleMemories::of);
        let mut modules: Vec<_> = modules.collect::<Result<_, _>>()?;
        let cells = MemoryCells {
            technology: &self.technology,
            batches: &batches,
            costs: &self.costs,
        };
        for (module, memory) in in_order_of_need(&mut modules, &cells, &resources)? {
            modules[module].plan(memory, &cells, &mut resources)?;
        }
        let mut declarations = Declarations::of(&design);
        for module in modules {
            module.build(&mut declarations);
        }
        Ok(())
    }
}

fn memories(module: HwModule<'_>) -> impl Iterator<Item = Memory<'_>> {
    let operations = module.operation().body();
    operations.filter_map(|operation| match OpKind::read(operation) {
        Some(OpKind::Memory(memory)) => Some(memory),
        _ => None,
    })
}

fn has_memories(module: HwModule<'_>) -> bool {
    memories(module).next().is_some()
}

/// The names of the module and of its first memory without contents. One with contents can
/// stay for registers and logic.
fn first_empty_memory(module: HwModule<'_>) -> Option<(String, String)> {
    let memory = memories(module).find(|memory| memory.contents.is_none())?;
    Some((module.name().to_owned(), memory.label().to_owned()))
}

/// The module and the memory of each memory. Those that only blocks can hold come first,
/// and then those with the most bits, because a small memory costs the least in LUTs.
fn in_order_of_need<'t, 'm>(
    modules: &mut [ModuleMemories<'t, 'm>],
    cells: &MemoryCells<'_, 't>,
    resources: &DesignResources<'m>,
) -> Result<Vec<(usize, usize)>, PassFailure> {
    let mut memories = Vec::new();
    for (at, module) in modules.iter_mut().enumerate() {
        for memory in 0..module.memories.len() {
            let has_other_place = !module.needs_blocks(memory, cells, resources)?;
            let bits = module.memories[memory].model.bits();
            memories.push(((has_other_place, Reverse(bits)), (at, memory)));
        }
    }
    memories.sort_by_key(|(need, _)| *need);
    Ok(memories.into_iter().map(|(_, memory)| memory).collect())
}

/// The memory cells, with the least that each batch can cost.
struct MemoryCells<'a, 't> {
    technology: &'t Technology,
    batches: &'a [(&'t Batch, f64)],
    costs: &'a Arc<dyn TargetCosts>,
}

impl<'a, 't> MemoryCells<'a, 't> {
    fn search<'m>(
        &self,
        memory: &'a MemoryModel<'m>,
        logic: &'a mut Logic<'m>,
        free: Resources,
    ) -> Search<'a, 't, 'm> {
        Search {
            cells: &self.technology.cells,
            batches: self.batches,
            costs: self.costs,
            luts: self.technology.luts(),
            memory,
            logic,
            free,
            lacks_resources: false,
        }
    }
}

struct PlannedMemory<'t, 'm> {
    model: MemoryModel<'m>,
    holder: Holder<'t, 'm>,
}

/// What a memory becomes.
enum Holder<'t, 'm> {
    /// A memory without reads, or without writes and contents, needs none.
    Nothing,
    Registers,
    Cells(Plan<'t, 'm>),
}

/// The memories of a module, which get their cells after those of all modules are known.
struct ModuleMemories<'t, 'm> {
    module: HwModule<'m>,
    nets: Nets<'m>,
    muxes: Muxes<'m>,
    logic: Logic<'m>,
    memories: Vec<PlannedMemory<'t, 'm>>,
    /// The bits that are constants because the contents do not change them.
    constants: Outputs<'m>,
}

impl<'t, 'm> ModuleMemories<'t, 'm> {
    /// Takes the registers and the logic around the memories into their ports.
    fn of(module: HwModule<'m>) -> Result<Self, PassFailure> {
        rewrite_module(module, |rewriter| {
            let mut nets = Nets::default();
            let models = MemoryModel::all(module, rewriter, &mut nets)?;
            let muxes = Muxes::of(module);
            let mut logic = Logic::new(rewriter.api());
            let mut memories = Vec::new();
            let mut constants = Outputs::new();
            for mut model in models {
                Absorber {
                    muxes: &muxes,
                    nets: &mut nets,
                    logic: &mut logic,
                }
                .absorb(rewriter, &mut model);
                rewriter.insert_before(model.operation, model.operation);
                model.take_constant_lanes(&mut constants);
                model.keep_used(|bit| muxes.is_read(bit));
                Sharer {
                    nets: &mut nets,
                    logic: &mut logic,
                }
                .share(rewriter, &mut model);
                memories.push(PlannedMemory {
                    model,
                    holder: Holder::Nothing,
                });
            }
            Ok(Self {
                module,
                nets,
                muxes,
                logic,
                memories,
                constants,
            })
        })
    }

    /// Whether neither registers nor cells without a block can hold a memory.
    fn needs_blocks(
        &mut self,
        memory: usize,
        cells: &MemoryCells<'_, 't>,
        resources: &DesignResources<'m>,
    ) -> Result<bool, PassFailure> {
        let model = &self.memories[memory].model;
        if model.has_no_use() {
            return Ok(false);
        }
        let without_blocks = Resources {
            blocks: Blocks::NONE,
            ..resources.free_in_each(self.module)
        };
        let mut search = cells.search(model, &mut self.logic, without_blocks);
        if search.fits_in_registers() {
            return Ok(false);
        }
        let api = self.module.operation().api;
        let plan = search.cheapest(api, f64::INFINITY);
        Ok(plan.map_err(crate::Error::from)?.is_none())
    }

    /// Chooses what holds a memory among the resources that are free.
    fn plan(
        &mut self,
        memory: usize,
        cells: &MemoryCells<'_, 't>,
        resources: &mut DesignResources<'m>,
    ) -> Result<(), PassFailure> {
        let PlannedMemory { model, holder } = &mut self.memories[memory];
        if model.has_no_use() {
            return Ok(());
        }
        let free = resources.free_in_each(self.module);
        let mut search = cells.search(model, &mut self.logic, free);
        let sites_in_registers = search.sites_in_registers();
        let api = self.module.operation().api;
        let plan = search.cheapest(api, sites_in_registers.unwrap_or(f64::INFINITY));
        *holder = match plan.map_err(crate::Error::from)? {
            Some(plan) => {
                resources.hold_memory(self.module, plan.resources());
                Holder::Cells(plan)
            }
            None if search.lacks_resources && !search.fits_in_registers() => {
                let all = cells.costs.device().resources();
                return Err(PassFailure::NoMemoryResources {
                    memory: model.name.clone(),
                    free: free_of_all(cells.technology, cells.batches, free, all),
                });
            }
            None if sites_in_registers.is_some() => Holder::Registers,
            None => {
                return Err(PassFailure::NoMemoryCell {
                    memory: model.name.clone(),
                })
            }
        };
        Ok(())
    }

    /// Makes the cells, and removes the memories that do not stay for registers.
    fn build(self, declarations: &mut Declarations<'m>) {
        let Self {
            module,
            mut nets,
            muxes,
            memories,
            constants: mut outputs,
            ..
        } = self;
        rewrite_module(module, |rewriter| {
            let mut mapped = Vec::new();
            for PlannedMemory { model, holder } in memories {
                match holder {
                    Holder::Registers => continue,
                    Holder::Nothing => {}
                    Holder::Cells(plan) => {
                        rewriter.insert_before(model.operation, model.operation);
                        Builder {
                            nets: &mut nets,
                            rewriter,
                            declarations,
                            memory: &model,
                            plan: &plan,
                        }
                        .build(&mut outputs);
                    }
                }
                mapped.push(model);
            }
            replace_outputs(module, rewriter, &mut nets, &muxes, &outputs, &mapped);
        });
    }
}

/// How much is free of each resource that memory cells take.
fn free_of_all(
    technology: &Technology,
    batches: &[(&Batch, f64)],
    free: Resources,
    all: Resources,
) -> String {
    let taken = batches.iter().map(|(batch, _)| batch.blocks());
    let taken = taken.fold(Blocks::NONE, Blocks::add);
    let sites = format!(
        "{} of the {} LUT sites that can hold a memory",
        free.memory_sites.0, all.memory_sites.0
    );
    let blocks = technology.bels.kinds_in(taken).map(|(kind, bel)| {
        let [free, all] = [free, all].map(|resources| resources.blocks.count(kind));
        format!("{free} of the {all} `{bel}` BELs")
    });
    let amounts: Vec<_> = std::iter::once(sites).chain(blocks).collect();
    amounts.join(" and ")
}

/// Puts the new bits in the place of the old ones, and removes the mapped memories. A
/// register of which some bits remain becomes narrower.
pub(super) fn replace_outputs<'m>(
    module: HwModule<'m>,
    rewriter: &mut Rewriter<'m>,
    nets: &mut Nets<'m>,
    muxes: &Muxes<'m>,
    outputs: &Outputs<'m>,
    mapped: &[MemoryModel<'m>],
) {
    let mut words = register_words(module, rewriter, nets, muxes, outputs);
    let ports = mapped.iter().flat_map(|memory| &memory.ports);
    for port in ports.clone() {
        if let [result] = port.results()[..] {
            rewriter.insert_before(*port, *port);
            let bits = bits_of(result, result.width(rewriter.api()) as usize);
            let word: Word<'m> = (bits.iter())
                .map(|bit| outputs.get(bit).copied().unwrap_or(NEVER))
                .collect();
            words.push((*port, nets.word(rewriter, &word)));
        }
    }
    let writes: Vec<_> = ports.filter(|port| port.results().is_empty()).collect();
    for (operation, word) in words {
        unsafe { rewriter.replace(operation, word) };
    }
    for write in writes {
        unsafe { rewriter.erase(*write) };
    }
    for memory in mapped {
        unsafe { rewriter.erase(memory.operation) };
    }
    erase_address_registers(rewriter, mapped);
}

/// The registers of which `outputs` has new bits, with the words that replace them.
pub(super) fn register_words<'m>(
    module: HwModule<'m>,
    rewriter: &mut Rewriter<'m>,
    nets: &mut Nets<'m>,
    muxes: &Muxes<'m>,
    outputs: &Outputs<'m>,
) -> Vec<(Operation<'m>, Value<'m>)> {
    let values: HashSet<_> = (outputs.keys())
        .filter_map(|bit| match bit {
            Bit::Signal { value, .. } => Some(*value),
            Bit::Constant(_) => None,
        })
        .collect();
    let mut words = Vec::new();
    for operation in module.operation().body() {
        let Some(OpKind::Register(register)) = OpKind::read(operation) else {
            continue;
        };
        let result = operation.results()[0];
        if values.contains(&result) {
            rewriter.insert_before(operation, operation);
            let word = remaining(rewriter, nets, muxes, outputs, &register, result);
            words.push((operation, word));
        }
    }
    words
}

/// Erases the address registers without a use, since the cells hold the address now.
fn erase_address_registers<'m>(rewriter: &mut Rewriter<'m>, mapped: &[MemoryModel<'m>]) {
    let reads = mapped.iter().flat_map(|memory| &memory.reads);
    let addresses = reads.filter_map(|read| read.asynchronous.as_ref());
    let values: HashSet<_> = addresses
        .flat_map(|read| &read.address)
        .filter_map(|bit| match bit {
            Bit::Signal { value, .. } => Some(*value),
            Bit::Constant(_) => None,
        })
        .collect();
    let api = rewriter.api();
    for value in values {
        let Some(operation) = value.defining_operation(api) else {
            continue;
        };
        let is_register = matches!(OpKind::read(operation), Some(OpKind::Register(_)));
        if is_register && value.users(api).next().is_none() {
            unsafe { rewriter.erase(operation) };
        }
    }
}

/// The new bits of a register, and a register for those of the others that have a use.
fn remaining<'m>(
    rewriter: &Rewriter<'m>,
    nets: &mut Nets<'m>,
    muxes: &Muxes<'m>,
    outputs: &Outputs<'m>,
    register: &Register<'m>,
    result: Value<'m>,
) -> Value<'m> {
    let api = rewriter.api();
    let bits = bits_of(result, result.width(api) as usize);
    let is_kept = |bit: &Bit<'m>| !outputs.contains_key(bit) && muxes.is_read(*bit);
    let kept: Vec<u32> = (0..)
        .zip(&bits)
        .filter(|(_, bit)| is_kept(bit))
        .map(|(at, _)| at)
        .collect();
    let narrow = |nets: &mut Nets<'m>, word: Value<'m>| {
        let word: Word<'m> = kept.iter().map(|at| Bit::of(api, word, *at)).collect();
        nets.word(rewriter, &word)
    };
    let mut held = Vec::new().into_iter();
    if !kept.is_empty() {
        let register = Register {
            next: narrow(nets, register.next),
            reset: register.reset.map(|reset| Reset {
                value: narrow(nets, reset.value),
                ..reset
            }),
            preset: register.preset.as_ref().map(|preset| {
                let source = preset.value();
                let mut value = BigUint::ZERO;
                for (to, from) in (0..).zip(&kept) {
                    value.set_bit(to, source.bit((*from).into()));
                }
                Constant::new(kept.len() as u32, &value)
            }),
            ..register.clone()
        };
        held = bits_of(
            rewriter.register(register.name.unwrap_or_default(), &register),
            kept.len(),
        )
        .into_iter();
    }
    let word: Word<'m> = (bits.iter())
        .map(|bit| match outputs.get(bit) {
            Some(new) => *new,
            None if is_kept(bit) => held.next().expect("every kept bit has a register"),
            None => NEVER,
        })
        .collect();
    nets.word(rewriter, &word)
}
