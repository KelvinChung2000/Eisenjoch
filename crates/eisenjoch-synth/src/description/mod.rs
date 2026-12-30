mod construction;
mod datapath;
mod datapaths;
mod elaboration;
mod error;
mod evaluation;
mod lut;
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
use crate::target::{Footprint, LutLibrary, Missing, TargetCosts};
use crate::technology::{BlackBoxes, KnownCell, Link, MapFile, NamedBels, NetKind, TechnologyMap};
use crate::{threads, TechnologyError};
use construction::{Construction, Elaborated};
use memory::{Batch, MemoryCell};
use source::{Files, Source};

/// What the manifest says about a cell with a description.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Entry {
    function: PathBuf,
    map: PathBuf,
    /// The Verilog macros for both files.
    #[serde(default)]
    defines: BTreeMap<String, String>,
    #[serde(default = "only_shape")]
    shapes: Vec<ShapeEntry>,
}

impl Entry {
    pub(crate) fn files(&self) -> impl Iterator<Item = &Path> {
        [&self.function, &self.map]
            .into_iter()
            .map(PathBuf::as_path)
    }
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
#[derive(Debug)]
pub(crate) struct Cells {
    sources: Vec<Source>,
    memories: Vec<Batch>,
    operators: OnceCell<Vec<Description>>,
}

/// What the entries in `[cells]` of a manifest give.
pub(crate) struct Library {
    pub(crate) cells: Cells,
    pub(crate) map: TechnologyMap,
    pub(crate) bels: NamedBels,
    /// The LUTs in the choice between constructions of an operator.
    pub(crate) luts: LutLibrary,
    /// The LUTs in the cover of the logic.
    pub(crate) cover_luts: LutLibrary,
    /// The cells that passes write by name.
    pub(crate) known: Vec<KnownCell>,
}

/// A generic cell, with a datapath for each of its shapes.
#[derive(Clone, Debug)]
pub(crate) struct Description {
    pub(crate) name: String,
    pub(crate) chain: Option<Chain>,
    pub(crate) options: Vec<CellOption>,
    pub(crate) starts: Vec<StartParameter>,
    pub(crate) shapes: Vec<Shape>,
}

impl Description {
    pub(crate) fn multiplies(&self) -> bool {
        self.shapes.iter().any(|shape| shape.datapath.multiplies())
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
        real: BlackBoxes<'_>,
    ) -> Result<Library, TechnologyError> {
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
        let map = TechnologyMap::new(maps, None)?;
        let elaborated = Elaborated::all(&cells, &map, real.file)?;
        let known = cells.iter().filter_map(|files| files.known).collect();
        let mut luts = None;
        let mut described = Vec::new();
        for (files, elaborated) in cells.into_iter().zip(elaborated) {
            let error = |complaint| TechnologyError::Description(files.error(complaint));
            files.check_interface(&elaborated).map_err(error)?;
            if files.known == Some(KnownCell::Lut) {
                let [construction, cover] = [NetKind::Operator, NetKind::Cover]
                    .map(|nets| lut::read(&files, &elaborated, real, nets).map_err(error));
                luts = Some((construction?, cover?));
                continue;
            }
            let construction = Construction::of(&files, &elaborated, real.facts);
            let construction = construction.map_err(error)?;
            if files.known.is_none() {
                described.push((files, construction));
            }
        }
        let ((luts, sites), (cover_luts, _)) = luts.expect("the manifest describes the LUT");

        let constructions = described.iter().map(|(_, construction)| construction);
        let blocks = constructions.clone().filter(|cell| cell.takes_blocks());
        let blocks = blocks.flat_map(|cell| &cell.shapes);
        let blocks = blocks.flat_map(|shape| shape.bels.keys().cloned());
        let shapes = constructions.flat_map(|cell| &cell.shapes);
        let lut_pins = shapes.flat_map(|shape| shape.lut_pins.iter().cloned());
        let bels = NamedBels::new(sites, blocks.collect(), lut_pins.collect())?;

        let sources = described.into_iter();
        let sources: Vec<_> = sources
            .map(|(files, construction)| Source::new(files, construction, &bels))
            .collect();
        let cells = Self {
            memories: Batch::all(&sources).map_err(TechnologyError::Description)?,
            sources,
            operators: OnceCell::new(),
        };
        Ok(Library {
            cells,
            map,
            bels,
            luts,
            cover_luts,
            known,
        })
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
        Some(known) if known.defines == file.defines => Ok(false),
        Some(_) => Err(TechnologyError::UnequalDefines {
            path: file.path.clone(),
        }),
    }
}
