mod device;
mod map_file;
pub(crate) mod template;
mod timing;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub(crate) use map_file::{MapFile, ModuleHeader};
pub(crate) use timing::{CellDelays, CellTiming, Delays};

use crate::description::memory::{MemoryCells, MemoryEntry};
use crate::description::{DescriptionError, Descriptions, Entry};
use crate::target::{BlockKind, Capacity, LutLibrary, NarrowArithmetic};
use device::{Devices, LutSites};
use template::Template;
use timing::Timing;

const MANIFEST: &str = "technology.toml";

#[derive(Debug, thiserror::Error)]
pub enum TechnologyError {
    #[error("cannot read {path:?}: {source}. Pass the directory of a technology, and list only files that it holds.")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path:?} is not a technology manifest. Correct it.\n{source}")]
    Manifest {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("{}:{line}: {complaint}", path.display())]
    Verilog {
        path: PathBuf,
        line: usize,
        complaint: &'static str,
    },
    #[error("The cell file does not declare `{cell}`. Add a black box with its ports.")]
    UnknownCell { cell: String },
    #[error("Cell `{cell}` has no port `{port}`. Name one of the ports in the cell file.")]
    UnknownPort { cell: String, port: String },
    #[error("Cell `{cell}` has no parameter `{parameter}`. Name one of the parameters in the cell file.")]
    UnknownParameter { cell: String, parameter: String },
    #[error("Module `{module}` in {path:?} uses `{name}`, which the techmap engine does not support. Write the template without it.")]
    UnsupportedSpecial {
        path: PathBuf,
        module: String,
        name: String,
    },
    #[error("The manifest does not say which BEL holds the LUTs. Add `[lut_sites]` to it.")]
    NoLutSites,
    #[error("The device has no `{bel}` BEL to fill a LUT site. Pass a device of the technology.")]
    NoLutBel { bel: String },
    #[error(
        "The manifest puts no `{bel}` BEL into a LUT site. Set `bels_for_each_site` to at least 1."
    )]
    EmptySite { bel: String },
    #[error("The manifest has no device `{name}`. Use one of these: {known}.")]
    UnknownDevice { name: String, known: String },
    #[error("Device `{device}` has a number for BEL `{bel}`, which neither `[lut_sites]` nor a shape names. Remove it.")]
    UnknownBel { device: String, bel: String },
    #[error("The shapes name {0} different BELs. Name at most {max}.", max = crate::target::Blocks::MAX_KINDS)]
    BlockKinds(usize),
    #[error(transparent)]
    Description(DescriptionError),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    cells: PathBuf,
    #[serde(default)]
    descriptions: BTreeMap<String, Entry>,
    luts: LutLibrary,
    narrow_arithmetic: NarrowArithmetic,
    #[serde(default)]
    timing: Timing,
    #[serde(default)]
    maps: BTreeMap<String, MapEntry>,
    #[serde(default)]
    pads: Option<Pads>,
    clock_buffer: Option<Buffer>,
    memories: Option<MemoryManifest>,
    lut_sites: Option<LutSites>,
    /// The number of BELs of each device.
    #[serde(default)]
    devices: BTreeMap<String, BTreeMap<String, u64>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryManifest {
    cells: BTreeMap<String, MemoryEntry>,
    costs: MemoryCosts,
}

/// What it costs to hold or to reach a memory in logic, in the unit of the costs of
/// the cells.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemoryCosts {
    /// A bit of a memory in a register.
    pub(crate) register_bit: f64,
    /// A bit of a 2:1 multiplexer.
    pub(crate) mux_bit: f64,
    /// A decoded write enable of a cell.
    pub(crate) write_select: f64,
    /// A function around the cell that the cell itself does not have.
    pub(crate) emulation: f64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapEntry {
    files: Vec<PathBuf>,
    #[serde(default)]
    macros: BTreeMap<String, String>,
}

/// The cells between the ports of the top module and the logic.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pads {
    pub(crate) input: Buffer,
    pub(crate) output: Buffer,
}

/// A cell that passes one bit on.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Buffer {
    pub(crate) cell: String,
    pub(crate) input: String,
    pub(crate) output: String,
}

/// The map files of one step, with their templates in the order of the module names.
/// A technology without described cells has an empty map for them.
#[derive(Debug, Default)]
pub(crate) struct TechnologyMap {
    pub(crate) files: Vec<MapFile>,
    pub(crate) templates: Vec<Template>,
}

/// The memory cells of the technology, and the cost of memories without them.
#[derive(Debug)]
pub(crate) struct Memories {
    /// The cheapest cell comes first.
    pub(crate) cells: MemoryCells,
    pub(crate) costs: MemoryCosts,
}

/// What a device family offers, read from a directory with a `technology.toml`, the
/// declarations of its cells and the map files that turn generic cells into them.
#[derive(Debug)]
pub struct Technology {
    pub(crate) cells: MapFile,
    pub(crate) descriptions: Descriptions,
    pub(crate) maps: BTreeMap<String, TechnologyMap>,
    pub(crate) pads: Option<Pads>,
    pub(crate) clock_buffer: Option<Buffer>,
    pub(crate) memories: Option<Memories>,
    pub(crate) narrow_arithmetic: NarrowArithmetic,
    devices: Devices,
    timing: BTreeMap<String, CellTiming>,
    luts: LutLibrary,
}

impl Technology {
    pub fn load(directory: &Path) -> Result<Self, TechnologyError> {
        let path = directory.join(MANIFEST);
        let text = std::fs::read_to_string(&path).map_err(|source| TechnologyError::Read {
            path: path.clone(),
            source,
        })?;
        let manifest: Manifest =
            toml::from_str(&text).map_err(|source| TechnologyError::Manifest {
                path,
                source: Box::new(source),
            })?;
        let cells = MapFile::read(directory.join(manifest.cells), BTreeMap::new())?;
        for buffer in (manifest.pads.iter())
            .flat_map(|pads| [&pads.input, &pads.output])
            .chain(&manifest.clock_buffer)
        {
            buffer.check(&cells)?;
        }
        let maps = manifest.maps.into_iter().map(|(name, entry)| {
            let files = entry.files.into_iter();
            let files = files.map(|file| MapFile::read(directory.join(file), entry.macros.clone()));
            let files = files.collect::<Result<Vec<_>, _>>()?;
            let templates = Template::all(&files)?;
            Ok((name, TechnologyMap { files, templates }))
        });
        let mut maps = maps.collect::<Result<BTreeMap<_, _>, TechnologyError>>()?;
        let shapes = manifest
            .descriptions
            .values()
            .flat_map(|entry| &entry.shapes);
        let blocks = shapes.filter_map(|shape| shape.bel.clone()).collect();
        let devices = Devices::new(manifest.lut_sites, blocks, manifest.devices)?;
        let read = |path| MapFile::read(path, BTreeMap::new());
        let (descriptions, mut files) = Descriptions::find(directory, manifest.descriptions, read)?;
        let memories = manifest.memories.map(|memories| {
            let (cells, maps) = MemoryCells::find(directory, memories.cells, read)?;
            files.extend(maps);
            Ok::<_, TechnologyError>(Memories {
                cells,
                costs: memories.costs,
            })
        });
        let memories = memories.transpose()?;
        let templates = Template::all(&files)?;
        maps.insert("cells".into(), TechnologyMap { files, templates });
        Ok(Self {
            descriptions,
            memories,
            maps,
            pads: manifest.pads,
            clock_buffer: manifest.clock_buffer,
            devices,
            narrow_arithmetic: manifest.narrow_arithmetic,
            timing: manifest.timing.of_cells(&cells)?,
            luts: manifest.luts,
            cells,
        })
    }

    pub fn luts(&self) -> &LutLibrary {
        &self.luts
    }

    /// What the device `name` of the manifest has.
    pub fn device(&self, name: &str) -> Result<Capacity, TechnologyError> {
        self.devices.named(name)
    }

    /// What a device with BELs of these types has.
    pub fn capacity<'t>(
        &self,
        bel_types: impl IntoIterator<Item = &'t str>,
    ) -> Result<Capacity, TechnologyError> {
        let bels = bel_types.into_iter().map(|bel_type| (bel_type, 1));
        self.devices.capacity(bels)
    }

    pub(crate) fn block_kind(&self, bel: &str) -> BlockKind {
        let kind = self.devices.kind(bel);
        kind.expect("the technology lists the BEL of each shape")
    }

    /// The delays of a cell. Every path starts and ends at a cell without them.
    pub(crate) fn timing(&self, cell: &str) -> Option<&CellTiming> {
        self.timing.get(cell)
    }

    /// Whether the cell file gives an attribute to a port. A cell that the file does
    /// not declare has none.
    pub(crate) fn marks(&self, cell: &str, port: &str, attribute: &str) -> bool {
        let mut cells = self.cells.modules.iter();
        let cell = cells.find(|header| header.name == cell);
        let port = cell.and_then(|cell| cell.port(port));
        port.is_some_and(|port| port.has(attribute))
    }
}

impl Buffer {
    fn check(&self, cells: &MapFile) -> Result<(), TechnologyError> {
        let cell = cells.modules.iter().find(|cell| cell.name == self.cell);
        let cell = cell.ok_or_else(|| TechnologyError::UnknownCell {
            cell: self.cell.clone(),
        })?;
        for port in [&self.input, &self.output] {
            if cell.port(port).is_none() {
                return Err(TechnologyError::UnknownPort {
                    cell: self.cell.clone(),
                    port: port.clone(),
                });
            }
        }
        Ok(())
    }
}
