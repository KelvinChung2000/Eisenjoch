mod construction;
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

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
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
use crate::target::{Footprint, Missing, TargetCosts};
use crate::technology::{BlackBox, Link, LutSites, MapFile, NamedBels, TechnologyMap};
use crate::{threads, TechnologyError};
use construction::Construction;
use memory::{Batch, MemoryCell};
use operator::Operator;
use source::{Files, Source};

/// What the manifest says about a cell with a description.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    /// The products that are worth the cell.
    minimum: Option<Minimum>,
    function: PathBuf,
    map: PathBuf,
    /// The macros for both files.
    #[serde(default)]
    defines: BTreeMap<String, String>,
    #[serde(default = "only_shape")]
    shapes: Vec<ShapeEntry>,
}

/// The values of the parameters that change widths or depths, for a form in which the
/// device has a cell.
#[derive(Clone, Debug, Default, Deserialize)]
struct ShapeEntry(BTreeMap<String, u32>);

fn only_shape() -> Vec<ShapeEntry> {
    vec![ShapeEntry::default()]
}

impl ShapeEntry {
    /// The names of the parameters, and their values in Verilog.
    fn settings(&self) -> impl Iterator<Item = (&str, String)> {
        let parameters = self.0.iter();
        parameters.map(|(name, value)| (name.as_str(), value.to_string()))
    }

    fn is_shape_of(&self, cell: &Cell<'_>) -> bool {
        self.0.iter().all(|(name, value)| {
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

impl fmt::Display for ShapeEntry {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let parameters = self.0.iter();
        let parameters: Vec<_> = parameters
            .map(|(name, value)| format!("{name} = {value}"))
            .collect();
        match parameters.is_empty() {
            true => write!(formatter, "the cell"),
            false => write!(formatter, "the shape `{}`", parameters.join(", ")),
        }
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
#[derive(Clone, Debug, PartialEq, Eq)]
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
    memories: Vec<Batch>,
    operators: OnceCell<Vec<Description>>,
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
    /// Reads the files of each cell in the directory of a technology, and finds the real
    /// cells that their map files instantiate.
    pub(crate) fn find(
        directory: &Path,
        entries: BTreeMap<String, Entry>,
        lut_sites: Option<LutSites>,
        black_box_file: &MapFile,
    ) -> Result<(Self, TechnologyMap, NamedBels), TechnologyError> {
        let black_boxes = BlackBox::all(black_box_file)?;
        let mut cells: Vec<Files> = Vec::new();
        let mut maps: Vec<MapFile> = Vec::new();
        for (name, entry) in entries {
            let (files, map) = Files::read(directory, &name, entry)?;
            is_new(&files.function, cells.iter().map(|known| &known.function))?;
            if is_new(&map, maps.iter())? {
                maps.push(map);
            }
            cells.push(files);
        }
        let map = TechnologyMap::new(maps)?;
        let constructions = Construction::all(&cells, &map, black_box_file, &black_boxes)?;

        let blocks = cells.iter().zip(&constructions);
        let blocks = blocks.filter(|(files, construction)| files.takes_blocks(construction));
        let blocks = blocks.flat_map(|(_, construction)| &construction.shapes);
        let blocks = blocks.flat_map(|shape| shape.bels.keys().cloned());
        let shapes = constructions.iter().flat_map(|cell| &cell.shapes);
        let lut_pins = shapes.flat_map(|shape| shape.lut_pins.iter().cloned());
        let bels = NamedBels::new(lut_sites, blocks.collect(), lut_pins.collect())?;

        let sources = cells.into_iter().zip(constructions);
        let sources: Vec<_> = sources
            .map(|(files, construction)| Source::new(files, construction, &bels))
            .collect();
        let cells = Self {
            memories: Batch::all(&sources).map_err(TechnologyError::Description)?,
            sources,
            operators: OnceCell::new(),
        };
        Ok((cells, map, bels))
    }

    /// The names of the cells with a chain, and the BEL pins that make it.
    pub(crate) fn links(&self) -> impl Iterator<Item = (&str, &Link)> {
        self.sources.iter().filter_map(|source| {
            let chain = source.construction.chain.as_ref()?;
            Some((source.files.name.as_str(), &chain.link))
        })
    }

    /// The cells with a shape that takes a BEL which a device `lacks`.
    pub(crate) fn missing(&self, lacks: impl Fn(&str) -> bool) -> BTreeMap<String, Missing> {
        let cells = self.sources.iter().filter_map(|source| {
            let missing = source.construction.missing(&lacks)?;
            Some((source.files.name.clone(), missing))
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
            let operators = self.sources.iter();
            let operators = operators.filter(|source| !source.construction.holds_memory);
            let operators: Vec<_> = operators.collect();
            let read = |source: &&Source| Description::read(source, api, costs);
            threads::map(&operators, read).into_iter().collect()
        });
        operators.map(Vec::as_slice)
    }

    /// Whether the technology has memory cells, on any device.
    pub(crate) fn have_memories(&self) -> bool {
        !self.memories.is_empty()
    }

    /// The memory cells that the device has in batches, with the least that a memory in one
    /// of their shapes can cost. The cheapest one comes first.
    pub(crate) fn memories(&self, costs: &dyn TargetCosts) -> Vec<(&Batch, f64)> {
        let memories = self.memories.iter();
        let memories = memories.filter(|batch| batch.is_in(costs.device(), &self.sources));
        let mut memories: Vec<_> = memories
            .map(|batch| (batch, batch.least_sites(costs.capacity())))
            .collect();
        memories.sort_by(|(_, left), (_, right)| left.total_cmp(right));
        memories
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
}

/// Whether no other cell names the file. One that several cells name has one text.
fn is_new<'f>(
    file: &MapFile,
    mut known: impl Iterator<Item = &'f MapFile>,
) -> Result<bool, TechnologyError> {
    match known.find(|known| known.path == file.path) {
        None => Ok(true),
        Some(known) if known.macros == file.macros => Ok(false),
        Some(_) => Err(TechnologyError::UnequalDefines {
            path: file.path.clone(),
        }),
    }
}
