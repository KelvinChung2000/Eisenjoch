mod absorb;
mod cells;
pub(super) mod logic;
pub(super) mod model;
pub(super) mod registers;
mod search;
pub(super) mod share;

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
use crate::view::{Constant, Design, HwModule, OpKind, Register, Reset};
use crate::wiring::Bit;
use absorb::Absorber;
use cells::Builder;
pub(super) use cells::{record, Outputs};
use logic::Logic;
use model::{bits_of, MemoryModel, Word, NEVER};
use search::Search;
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
        let Some((module, memory)) = modules.find_map(first_memory) else {
            return Ok(());
        };
        let cells = &self.technology.cells;
        let api = design.operation().api;
        let have_memories = cells.have_memories(api, &self.costs);
        if !have_memories.map_err(crate::Error::from)? {
            return Err(PassFailure::NoMemories { module, memory });
        }
        let batches = cells.memories(api, &self.costs);
        let batches = batches.map_err(crate::Error::from)?;
        let mut declarations = Declarations::of(&design);
        let mut resources = DesignResources::of_memories(&design, &*self.costs)?;
        for module in design.modules() {
            rewrite_module(module, |rewriter| {
                let costs = &self.costs;
                let declarations = &mut declarations;
                map_module(
                    module,
                    &self.technology,
                    &batches,
                    costs,
                    &mut resources,
                    declarations,
                    rewriter,
                )
            })?;
        }
        Ok(())
    }
}

/// The names of the module and of its first memory.
fn first_memory(module: HwModule<'_>) -> Option<(String, String)> {
    let mut operations = module.operation().body();
    operations.find_map(|operation| match OpKind::read(operation) {
        Some(OpKind::Memory(memory)) => Some((module.name().to_owned(), memory.label().to_owned())),
        _ => None,
    })
}

fn map_module<'m>(
    module: HwModule<'m>,
    technology: &Technology,
    batches: &[(&Batch, f64)],
    costs: &Arc<dyn TargetCosts>,
    resources: &mut DesignResources<'m>,
    declarations: &mut Declarations<'m>,
    rewriter: &mut Rewriter<'m>,
) -> Result<(), PassFailure> {
    let mut nets = Nets::default();
    let models = MemoryModel::all(module, rewriter, &mut nets)?;
    if models.is_empty() {
        return Ok(());
    }
    let muxes = Muxes::of(module);
    let mut logic = Logic::new(rewriter.api());
    let mut outputs = Outputs::new();
    let mut mapped = Vec::new();
    for mut memory in models {
        Absorber {
            muxes: &muxes,
            nets: &mut nets,
            logic: &mut logic,
        }
        .absorb(rewriter, &mut memory);
        rewriter.insert_before(memory.operation, memory.operation);
        memory.keep_used(|bit| muxes.is_read(bit));
        Sharer {
            nets: &mut nets,
            logic: &mut logic,
        }
        .share(rewriter, &mut memory);
        if memory.reads.is_empty() || memory.writes.is_empty() {
            mapped.push(memory);
            continue;
        }
        let mut search = Search {
            cells: &technology.cells,
            batches,
            costs,
            memory: &memory,
            logic: &mut logic,
            free: resources.free_in_each(module),
            lacks_resources: false,
        };
        let sites_in_registers =
            (memory.has_one_write_clock()).then(|| search.sites_in_registers());
        let plan = search.cheapest(rewriter.api(), sites_in_registers.unwrap_or(f64::INFINITY));
        let plan = match (plan.map_err(crate::Error::from)?, sites_in_registers) {
            (Some(plan), _) => plan,
            (None, in_registers)
                if search.lacks_resources
                    && in_registers
                        .is_none_or(|sites| sites > costs.capacity().sites().0 as f64) =>
            {
                let all = costs.device().resources();
                return Err(PassFailure::NoMemoryResources {
                    memory: memory.name.clone(),
                    free: free_of_all(technology, batches, search.free, all),
                });
            }
            (None, Some(_)) => continue,
            (None, None) => {
                return Err(PassFailure::NoMemoryCell {
                    memory: memory.name.clone(),
                })
            }
        };
        Builder {
            nets: &mut nets,
            rewriter,
            declarations,
            memory: &memory,
            plan: &plan,
        }
        .build(&mut outputs);
        resources.hold_memory(module, plan.resources());
        mapped.push(memory);
    }
    replace_outputs(module, rewriter, &mut nets, &muxes, &outputs, &mapped);
    Ok(())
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
