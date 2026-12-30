use std::sync::Arc;

use super::map_memories::logic::Logic;
use super::map_memories::model::{MemoryModel, Word};
use super::map_memories::registers::{known_start, Surroundings};
use super::map_memories::share::Sharer;
use super::map_memories::{record, replace_outputs, Outputs};
use super::nets::Nets;
use super::pins::Muxes;
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::target::{AddedLogic, Resources, Sites, TargetCosts};
use crate::view::HwModule;

/// Turns each memory into one register for each word, with a decoder for each write and
/// a tree of muxes for each read. A memory without writes becomes constants.
#[derive(Clone)]
pub(super) struct MapMemoriesToRegisters {
    costs: Arc<dyn TargetCosts>,
}

impl Pass for MapMemoriesToRegisters {
    type Unit<'m> = HwModule<'m>;

    const NAME: &'static str = "map-memories-to-registers";
    const SUMMARY: &'static str = "Turn memories into registers and muxes";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            costs: setup.costs(),
        })
    }

    fn run(&self, module: HwModule<'_>) -> Result<(), PassFailure> {
        rewrite_module(module, |rewriter| {
            map_module(module, &*self.costs, rewriter)
        })
    }
}

fn map_module<'m>(
    module: HwModule<'m>,
    costs: &dyn TargetCosts,
    rewriter: &mut Rewriter<'m>,
) -> Result<(), PassFailure> {
    let mut nets = Nets::default();
    let mut memories = MemoryModel::all(module, rewriter, &mut nets)?;
    if memories.is_empty() {
        return Ok(());
    }
    let muxes = Muxes::of(module);
    let mut logic = Logic::new(rewriter.api());
    let mut outputs = Outputs::new();
    let mut registers = AddedLogic::default();
    for memory in &mut memories {
        if !memory.has_one_write_clock() {
            return Err(PassFailure::SeveralWriteClocks {
                memory: memory.name.clone(),
            });
        }
        rewriter.insert_before(memory.operation, memory.operation);
        memory.keep_used(|bit| muxes.is_read(bit));
        Sharer {
            nets: &mut nets,
            logic: &mut logic,
        }
        .share(rewriter, memory);
        if memory.has_no_use() {
            continue;
        }
        let mut surroundings = Surroundings {
            nets: &mut nets,
            rewriter,
            name: &memory.name,
        };
        let without_writes = memory
            .contents
            .as_ref()
            .filter(|_| memory.writes.is_empty());
        let words: Vec<_> = if let Some(contents) = without_writes {
            contents.constants()
        } else {
            registers = registers + AddedLogic::registers(memory.depth * memory.width);
            let rows = 0..memory.depth;
            rows.map(|row| word(&mut surroundings, memory, row))
                .collect()
        };
        for read in &memory.reads {
            if let Some(read) = &read.asynchronous {
                let data = surroundings
                    .nets
                    .row(surroundings.rewriter, &words, &read.address);
                record(&mut outputs, &read.targets, &data);
            }
            if let Some(read) = &read.synchronous {
                let data = surroundings
                    .nets
                    .row(surroundings.rewriter, &words, &read.address);
                let data = surroundings.output_register(memory, read, data);
                record(&mut outputs, &read.targets, &data);
            }
        }
    }
    replace_outputs(module, rewriter, &mut nets, &muxes, &outputs, &memories);
    module.set_memory_resources(
        module.memory_resources()
            + Resources {
                sites: Sites(costs.added_logic(registers).ceil() as u64),
                ..Resources::default()
            },
    );
    Ok(())
}

/// The registers of one word. Lanes that the same writes enable share a register.
fn word<'m>(
    surroundings: &mut Surroundings<'_, 'm>,
    memory: &MemoryModel<'m>,
    row: usize,
) -> Word<'m> {
    let writes = &memory.writes;
    let lanes: Vec<usize> = (0..memory.width).collect();
    let runs: Vec<_> = lanes
        .chunk_by(|low, high| {
            let mut writes = writes.iter();
            writes.all(|write| write.enable[*low] == write.enable[*high])
        })
        .collect();
    let rewriter = surroundings.rewriter;
    let mut word = Word::new();
    for run in &runs {
        let lanes = run[0]..run[0] + run.len();
        let mut next: Word<'m> = Word::new();
        let mut hits = Word::new();
        for write in writes {
            let is_row = surroundings.nets.selects_row(rewriter, &write.address, row);
            let hit = surroundings
                .nets
                .every(rewriter, &[write.enable[lanes.start], is_row]);
            let data = &write.data[lanes.clone()];
            next = match hits.is_empty() {
                true => data.to_vec(),
                false => surroundings
                    .nets
                    .select(rewriter, &vec![hit; run.len()], data, &next),
            };
            hits.push(hit);
        }
        let enable = surroundings.nets.either(rewriter, &hits);
        let suffix = match runs.len() {
            1 => row.to_string(),
            _ => format!("{row}_{}", lanes.start),
        };
        let clock = &writes[0].clock;
        let start = memory.contents.as_ref().and_then(|contents| {
            let start: Vec<_> = lanes.map(|lane| contents.bit(row, lane)).collect();
            known_start(&start)
        });
        word.extend(surroundings.register(&suffix, clock, &next, enable, None, start.as_deref()));
    }
    word
}
