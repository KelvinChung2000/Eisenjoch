use std::collections::BTreeMap;
use std::ops::Add;
use std::sync::Arc;

use num_bigint::BigUint;
use once_cell::sync::OnceCell;

use super::behaviour::{Reader, Start};
use super::cell::{MemoryCell, MemoryShape};
use super::gates::GateReader;
use super::ports::Module;
use crate::description::elaboration::{elaborate, Copy};
use crate::description::source::{InputKind, Source};
use crate::description::{Complaint, DescriptionError};
use crate::ffi::Api;
use crate::target::{Blocks, Capacity, Device, Footprint, TargetCosts};
use crate::view::HwModule;

/// The width of the values that show where a start parameter goes.
const START_WIDTH: usize = 512;

/// A value whose bits show no order, and whose lowest bit is set.
fn pattern(parameter: usize) -> BigUint {
    let words = START_WIDTH / 64;
    let words = (0..words).flat_map(|word| {
        let seed = (parameter * words + word + 1) as u64;
        let mixed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        let mixed = (mixed ^ mixed >> 31).wrapping_mul(0x94d0_49bb_1331_11eb);
        [mixed as u32, (mixed >> 32) as u32]
    });
    BigUint::new(words.collect()) | BigUint::from(1_u32)
}

/// The shapes that take blocks of the same kinds, or none, which one elaboration reads.
#[derive(Debug, Default)]
pub(crate) struct Batch {
    /// The shapes of each cell, all by their places.
    shapes: BTreeMap<usize, Vec<usize>>,
    footprints: Vec<Footprint>,
    cells: OnceCell<Vec<MemoryCell>>,
}

/// The shapes of one cell that an elaboration reads.
struct Selection<'t> {
    source: &'t Source,
    shapes: &'t [usize],
    starts: Vec<Start>,
}

impl Batch {
    /// Divides the shapes of the sources that have a memory.
    pub(in crate::description) fn all(sources: &[Source]) -> Result<Vec<Self>, DescriptionError> {
        let mut batches: BTreeMap<_, Self> = BTreeMap::new();
        let memories = sources.iter().enumerate();
        let memories = memories.filter(|(_, source)| source.construction.holds_memory);
        for (place, source) in memories {
            let files = &source.files;
            if files.entry.minimum.is_some() || source.construction.chain.is_some() {
                return Err(files.error(Complaint::MemoryWithDatapath));
            }
            for (shape, taken) in source.footprints.iter().enumerate() {
                let batch = batches.entry(taken.blocks.kinds()).or_default();
                batch.shapes.entry(place).or_default().push(shape);
                batch.footprints.push(*taken);
            }
        }
        Ok(batches.into_values().collect())
    }

    /// Whether a device has the shapes, which all need the same kind of block.
    pub(in crate::description) fn is_in(&self, device: &Device, sources: &[Source]) -> bool {
        let mut shapes = self.shapes.iter().flat_map(|(place, shapes)| {
            let cell = sources[*place].files.name.as_str();
            shapes.iter().map(move |shape| (cell, *shape))
        });
        shapes.all(|(cell, shape)| device.offers(cell, shape))
    }

    /// The blocks that one cell of each shape takes.
    pub(crate) fn blocks(&self) -> Blocks {
        let blocks = self.footprints.iter().map(|taken| taken.blocks);
        blocks.fold(Blocks::NONE, Blocks::add)
    }

    /// The least that a memory in one of the shapes can cost.
    pub(in crate::description) fn least_sites(&self, capacity: Capacity) -> f64 {
        let sites = self.footprints.iter().map(|taken| taken.sites(capacity));
        sites.fold(f64::INFINITY, f64::min)
    }

    /// The cells, which the first call elaborates.
    pub(in crate::description) fn read(
        &self,
        sources: &[Source],
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<&[MemoryCell], DescriptionError> {
        let cells = self.cells.get_or_try_init(|| {
            let selections = self.shapes.iter();
            let selections =
                selections.map(|(place, shapes)| Selection::new(&sources[*place], shapes));
            let selections: Vec<_> = selections.collect();
            let copies: Vec<_> = selections.iter().flat_map(Selection::copies).collect();
            elaborate(&copies, None, api, costs, |mut modules| {
                let mut cells = Vec::new();
                for selection in &selections {
                    let (own, others) = modules.split_at(selection.shapes.len());
                    let read = selection.read(own);
                    cells
                        .extend(read.map_err(|complaint| selection.source.files.error(complaint))?);
                    modules = others;
                }
                Ok(cells)
            })
        });
        cells.map(Vec::as_slice)
    }
}

impl<'t> Selection<'t> {
    fn new(source: &'t Source, shapes: &'t [usize]) -> Self {
        let starts = source.files.starts().into_iter().enumerate();
        let starts = starts.map(|(at, name)| Start {
            name: name.to_owned(),
            value: pattern(at),
        });
        Self {
            source,
            shapes,
            starts: starts.collect(),
        }
    }

    fn copies(&self) -> impl Iterator<Item = Copy<'t>> + '_ {
        let value = |start: &Start| format!("{START_WIDTH}'h{:x}", start.value);
        self.shapes.iter().map(move |shape| Copy {
            files: &self.source.files,
            shape: *shape,
            starts: self.starts.iter().map(value).collect(),
        })
    }

    /// Reads the module of each shape. The shapes that behave alike are one cell.
    fn read(&self, modules: &[HwModule<'_>]) -> Result<Vec<MemoryCell>, Complaint> {
        let Source {
            files, footprints, ..
        } = self.source;
        let mut shapes = Vec::new();
        for (shape, module) in self.shapes.iter().zip(modules) {
            let gates = GateReader::read(*module)?;
            let mut outputs = gates.outputs.iter().map(|(name, _)| name);
            if let Some(port) = outputs.find(|name| files.kind(name) != InputKind::Port) {
                return Err(files.port_without_map(port));
            }
            let inputs = gates.inputs.iter();
            let kinds = inputs.map(|input| files.kind(&input.name)).collect();
            shapes.push((*shape, Module { gates, kinds }));
        }
        shapes.sort_by_key(|(_, module)| std::cmp::Reverse(module.gates.width));
        let mut start_of = BTreeMap::new();
        let mut read = Vec::new();
        for (at, module) in &shapes {
            let behaviour = Reader {
                module,
                starts: &self.starts,
                start_of: &mut start_of,
            }
            .read()?;
            let shape = MemoryShape {
                parameters: files.entry.shapes[*at].0.clone().into_iter().collect(),
                address_bits: module.gates.address_bits,
                width: module.gates.width,
                lane: behaviour.lane,
                footprint: footprints[*at],
            };
            read.push((*at, shape, behaviour));
        }
        let mut starts = self.starts.iter().map(|start| &start.name);
        if let Some(parameter) = starts.find(|name| !start_of.values().any(|known| known == *name))
        {
            return Err(Complaint::HiddenShape {
                parameter: parameter.clone(),
            });
        }
        read.sort_by_key(|(at, ..)| *at);
        let mut cells: Vec<MemoryCell> = Vec::new();
        for (_, shape, behaviour) in read {
            let mut known = cells.iter_mut();
            match known.find(|cell| cell.groups == behaviour.groups) {
                Some(cell) => cell.shapes.push(shape),
                None => cells.push(MemoryCell {
                    name: files.name.clone(),
                    shapes: vec![shape],
                    shared_clocks: behaviour.shared_clocks,
                    groups: behaviour.groups,
                }),
            }
        }
        Ok(cells)
    }
}
