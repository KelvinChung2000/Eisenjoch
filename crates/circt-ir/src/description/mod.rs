mod datapath;
mod datapaths;
mod elaboration;
mod error;
mod evaluation;
pub(crate) mod memory;
pub(crate) mod operator;
mod options;
mod reader;
mod source;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Add;
use std::path::Path;
use std::sync::Arc;

use once_cell::sync::OnceCell;
use serde::Deserialize;

pub(crate) use datapath::{
    nodes_of, Arm, Consumer, Control, Datapath, Effect, InputPort, Level, Node, NodeId, PathBit,
    PathWord, PortBit, PortId, RegisterNode, Role, Trigger,
};
pub(crate) use error::Complaint;
pub use error::DescriptionError;
pub(crate) use options::{CellOption, Domains, Relation};

use crate::cell::{Cell, Setting};
use crate::ffi::Api;
use crate::target::{Blocks, Footprint, Missing, TargetCosts};
use crate::technology::{Link, MapFile, NamedBels};
use crate::view::{HwModule, OpKind};
use crate::{threads, TechnologyError};
use datapaths::ZEROS;
use elaboration::{elaborate, Copy};
use memory::{Batch, MemoryCell};
use operator::Operator;
use source::Source;

/// What the manifest says about a cell with a description.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    /// The products that are worth the cell.
    pub(crate) minimum: Option<Minimum>,
    pub(crate) chain: Option<Chain>,
    pub(crate) shapes: Vec<ShapeEntry>,
}

/// A form in which the device has a cell.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShapeEntry {
    /// The LUT sites that the cell takes, in the unit of the LUT areas.
    area: f64,
    /// The type of BEL that holds the cell, for one that multiplies or has a memory.
    pub(crate) bel: Option<String>,
    /// The number of these BELs.
    #[serde(default = "one")]
    bels: u64,
    /// The pin of the LUT BELs that can hold the cell, if not all of them can.
    pub(crate) lut_pin: Option<String>,
    /// The values of the parameters that change widths or depths.
    #[serde(default)]
    parameters: BTreeMap<String, u32>,
}

impl Entry {
    /// What a device lacks for the cell, if it `lacks` a BEL. Each shape needs the BEL of
    /// the chain.
    fn missing(&self, lacks: impl Fn(&str) -> bool) -> Option<Missing> {
        let of_chain = self.chain.as_ref().map(|chain| &chain.link.bel);
        let mut bels = BTreeSet::new();
        let mut shapes = BTreeSet::new();
        for (at, shape) in self.shapes.iter().enumerate() {
            for bel in of_chain.into_iter().chain(&shape.bel) {
                if lacks(bel) {
                    bels.insert(bel.clone());
                    shapes.insert(at);
                }
            }
        }
        (!shapes.is_empty()).then_some(Missing {
            bels,
            is_whole_cell: shapes.len() == self.shapes.len(),
            shapes,
        })
    }
}

fn one() -> u64 {
    1
}

impl ShapeEntry {
    fn footprint(&self, named: &NamedBels) -> Footprint {
        let blocks = self.bel.iter().map(|bel| named.blocks(bel, self.bels));
        Footprint {
            area: self.area,
            memory_area: self.lut_pin.as_ref().map_or(0.0, |_| self.area),
            blocks: blocks.fold(Blocks::NONE, Blocks::add),
        }
    }

    fn is_shape_of(&self, cell: &Cell<'_>) -> bool {
        self.parameters.iter().all(|(name, value)| {
            cell.parameters.iter().any(|(parameter, setting)| {
                let is_value = match setting {
                    Setting::Integer(constant) => constant.value() == (*value).into(),
                    Setting::Text(_) => false,
                };
                parameter == name && is_value
            })
        })
    }
}

/// The smallest widths of a product that is worth a cell.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Minimum {
    pub(crate) operand: u32,
    pub(crate) result: u32,
}

/// The ports of a cell that dedicated wires connect to its neighbours.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Chain {
    pub(crate) output: String,
    pub(crate) input: String,
    /// The pins of the BEL that these ports become.
    link: Link,
}

/// The generic cells of a technology, which Verilog describes. A pass reads those that it
/// needs.
#[derive(Debug, Default)]
pub(crate) struct Cells {
    sources: Vec<Source>,
    kinds: OnceCell<Kinds>,
    operators: OnceCell<Vec<Description>>,
}

/// The cells by what their modules hold.
#[derive(Debug)]
struct Kinds {
    operators: Vec<usize>,
    memories: Vec<Batch>,
}

/// A generic cell, with a datapath for each of its shapes.
#[derive(Clone, Debug)]
pub(crate) struct Description {
    pub(crate) name: String,
    pub(crate) minimum: Option<Minimum>,
    pub(crate) chain: Option<Chain>,
    pub(crate) options: Vec<CellOption>,
    pub(crate) starts: Vec<StartParameter>,
    pub(crate) shapes: Vec<Shape>,
}

impl Description {
    pub(crate) fn adds(&self) -> bool {
        let mut anchors = self.shapes.iter().map(|shape| shape.datapath.anchor());
        anchors.any(|anchor| matches!(anchor, Some((_, Operator::Add))))
    }

    /// Only a cell that multiplies has a minimum.
    pub(crate) fn multiplies(&self) -> bool {
        self.minimum.is_some()
    }
}

/// A parameter that sets the start of registers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StartParameter {
    pub(crate) name: String,
    pub(crate) width: u32,
}

#[derive(Clone, Debug)]
pub(crate) struct Shape {
    pub(crate) footprint: Footprint,
    pub(crate) parameters: Vec<(String, u32)>,
    pub(crate) datapath: Datapath,
}

impl Cells {
    /// Finds the files of each cell in the directory of a technology. Returns their map
    /// files too.
    pub(crate) fn find(
        directory: &Path,
        entries: BTreeMap<String, Entry>,
        bels: &NamedBels,
    ) -> Result<(Self, Vec<MapFile>), TechnologyError> {
        let sources = entries.into_iter();
        let sources = sources.map(|(name, entry)| Source::find(directory, &name, entry, bels));
        let sources = sources.collect::<Result<Vec<_>, _>>()?;
        let (sources, maps) = sources.into_iter().unzip();
        let cells = Self {
            sources,
            ..Self::default()
        };
        Ok((cells, maps))
    }

    /// The names of the cells with a chain, and the BEL pins that make it.
    pub(crate) fn links(&self) -> impl Iterator<Item = (&str, &Link)> {
        self.sources.iter().filter_map(|source| {
            let chain = source.entry.chain.as_ref()?;
            Some((source.name.as_str(), &chain.link))
        })
    }

    /// The cells with a shape or a chain that names a BEL which a device `lacks`.
    pub(crate) fn missing(&self, lacks: impl Fn(&str) -> bool) -> BTreeMap<String, Missing> {
        let cells = self.sources.iter().filter_map(|source| {
            let missing = source.entry.missing(&lacks)?;
            Some((source.name.clone(), missing))
        });
        cells.collect()
    }

    /// What `cell` takes of a device, if it is one of these.
    pub(crate) fn footprint(&self, cell: &Cell<'_>) -> Option<Footprint> {
        let mut sources = self.sources.iter();
        sources.find_map(|source| source.footprint(cell))
    }

    /// The cells without a memory.
    pub(crate) fn operators(
        &self,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<&[Description], DescriptionError> {
        let operators = self.operators.get_or_try_init(|| {
            let operators = &self.kinds(api, costs)?.operators;
            let read = |place: &usize| Description::read(&self.sources[*place], api, costs);
            threads::map(operators, read).into_iter().collect()
        });
        operators.map(Vec::as_slice)
    }

    /// Whether the technology has memory cells, on any device.
    pub(crate) fn have_memories(
        &self,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<bool, DescriptionError> {
        Ok(!self.kinds(api, costs)?.memories.is_empty())
    }

    /// The memory cells that the device has in batches, with the least that a memory in one
    /// of their shapes can cost. The cheapest one comes first.
    pub(crate) fn memories(
        &self,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<Vec<(&Batch, f64)>, DescriptionError> {
        let memories = self.kinds(api, costs)?.memories.iter();
        let memories = memories.filter(|batch| batch.is_in(costs.device(), &self.sources));
        let mut memories: Vec<_> = memories
            .map(|batch| (batch, batch.least_sites(costs.capacity())))
            .collect();
        memories.sort_by(|(_, left), (_, right)| left.total_cmp(right));
        Ok(memories)
    }

    /// The memory cells of a batch.
    pub(crate) fn read<'t>(
        &'t self,
        batch: &'t Batch,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<&'t [MemoryCell], DescriptionError> {
        batch.read(&self.sources, api, costs)
    }

    /// Elaborates the first shape of each cell to see whether it has a memory.
    fn kinds(
        &self,
        api: &'static Api,
        costs: &Arc<dyn TargetCosts>,
    ) -> Result<&Kinds, DescriptionError> {
        self.kinds.get_or_try_init(|| {
            let copies = self.sources.iter().map(|source| Copy {
                source,
                shape: 0,
                starts: vec![ZEROS.to_owned(); source.starts().len()],
            });
            let copies: Vec<_> = copies.collect();
            let holds_memory = |module: &HwModule<'_>| {
                let mut operations = module.operation().body();
                operations
                    .any(|operation| matches!(OpKind::read(operation), Some(OpKind::Memory(_))))
            };
            let memories: Vec<bool> = match copies.is_empty() {
                true => Vec::new(),
                false => elaborate(&copies, None, api, costs, |modules| {
                    Ok(modules.iter().map(holds_memory).collect())
                })?,
            };
            let (memories, operators): (Vec<_>, Vec<_>) =
                (0..self.sources.len()).partition(|place| memories[*place]);
            Ok(Kinds {
                operators,
                memories: Batch::all(&self.sources, &memories)?,
            })
        })
    }
}
