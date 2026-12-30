pub(crate) mod attributes;
mod black_box;
mod condition;
pub(crate) mod constructions;
mod delay_file;
mod device;
pub(crate) mod digest;
pub(crate) mod elaboration;
pub(crate) mod known_cell;
mod link;
mod map_file;
pub(crate) mod template;
mod timing;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use eisenjoch_db::chipdb::ChipDb;
use serde::Deserialize;

pub(crate) use black_box::{BlackBox, BlackBoxes};
pub use delay_file::DelayFault;
pub(crate) use device::{LutSites, NamedBels};
pub(crate) use known_cell::KnownCell;
pub(crate) use link::Link;
pub(crate) use map_file::{MapFile, ModuleHeader};
pub(crate) use timing::{CellDelays, CellTiming, NetDelays, NetKind, Pin};

use crate::description::{Cells, DescriptionError, Entry, Library};
use crate::passes::MAPPING_PIPELINE;
use crate::target::{Device, LutLibrary};
use crate::Error;
use attributes::Role;
use constructions::{ConstructionEntry, Constructions};
use digest::Digest;
use template::Template;

const MANIFEST: &str = "technology.toml";
const BEL_MAP: &str = "bels";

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
    #[error("{path:?} is not an SDF file. Correct it.\n{source}")]
    DelayFile {
        path: PathBuf,
        source: Box<sdf::ParseError>,
    },
    #[error(
        "{path:?} has no time unit, and SDF then takes 1 ns. Add `(TIMESCALE 1ps)` to its header."
    )]
    NoTimescale { path: PathBuf },
    #[error("The delays of cell `{cell}` in {path:?} are wrong. {fault}")]
    Delays {
        path: PathBuf,
        cell: String,
        fault: DelayFault,
    },
    #[error(
        "The manifest describes no LUT. Add `[cells.lut]`, with a shape for each number of inputs."
    )]
    NoLut,
    #[error("The manifest describes only one of the cells `[cells.input_pad]` and `[cells.output_pad]`. Add the other one, or remove both.")]
    OnePad,
    #[error("The cell file has `net_delay` on {0} cells. Give it to the largest LUT cell, and to no other.")]
    NetDelays(usize),
    #[error("{}:{line}: {place} has the attribute `{attribute}`, which this file cannot give. {known}", path.display())]
    UnknownAttribute {
        path: PathBuf,
        line: usize,
        place: String,
        attribute: String,
        known: String,
    },
    #[error("{}:{line}: Attribute `{attribute}` of module `{module}` has a wrong value. Give it {expected}.", path.display())]
    AttributeValue {
        path: PathBuf,
        line: usize,
        module: String,
        attribute: String,
        expected: &'static str,
    },
    #[error("{}: Cell `{cell}` has the attribute `{attribute}` and no `{needed}`. Add `{needed}` to its module, or remove `{attribute}`.", path.display())]
    IncompleteCell {
        path: PathBuf,
        cell: String,
        attribute: &'static str,
        needed: &'static str,
    },
    #[error("Two cells name the file {path:?} with different `defines`. Give both the same `defines`, or a file for each.")]
    UnequalDefines { path: PathBuf },
    #[error("The function and map files of the cells do not elaborate.\n{0}")]
    Elaboration(Box<Error>),
    #[error("Module `{module}` in {path:?} uses `{name}`, which the techmap engine does not support. Write the template without it.")]
    UnsupportedSpecial {
        path: PathBuf,
        module: String,
        name: String,
    },
    #[error("The device has no `{bel}` BEL to fill a LUT site. Pass a device of the technology.")]
    NoLutBel { bel: String },
    #[error("No `{bel}` BEL of the device has the pin `{pin}`, which the chain of `{cell}` needs. Correct `chain_in` and `chain_out` in the cell file.")]
    NoChainPin {
        cell: String,
        bel: String,
        pin: String,
    },
    #[error("No dedicated wires of the device lead from pin `{output}` of one `{bel}` BEL to pin `{input}` of another, as the chain of `{cell}` needs. Correct `chain_in` and `chain_out` in the cell file, or remove them from the function file.")]
    NoChainLink {
        cell: String,
        bel: String,
        output: String,
        input: String,
    },
    #[error("The cells that multiply or have a memory take {0} types of BEL. Give them at most {max}.", max = crate::target::Blocks::MAX_KINDS)]
    BlockKinds(usize),
    #[error("The cells have the LUT pins `{pins}`. Name one `lut_pin`, which all LUT BELs with a memory have.")]
    MemoryPins { pins: String },
    #[error("The device has no LUT site whose `{bel}` BELs have the pin `{pin}`, which `lut_pin` of a cell names. Correct the pin, or remove the shapes with that cell.")]
    NoMemoryPin { bel: String, pin: String },
    #[error("{path:?} describes an operator and has {modules} modules. Give each function file of `[constructions]` one module.")]
    OperatorFile { path: PathBuf, modules: usize },
    #[error("{path:?} cannot build the operator `{operator}`. {fault}")]
    Construction {
        path: PathBuf,
        operator: String,
        fault: String,
    },
    #[error(transparent)]
    Description(DescriptionError),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    black_boxes: PathBuf,
    timing: PathBuf,
    #[serde(default)]
    cells: BTreeMap<String, Entry>,
    #[serde(default)]
    maps: BTreeMap<String, MapEntry>,
    #[serde(default)]
    constructions: BTreeMap<String, ConstructionEntry>,
    #[serde(default)]
    construction_helpers: Vec<PathBuf>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapEntry {
    files: Vec<PathBuf>,
    /// The declarations of the cells that only this map instantiates.
    #[serde(default)]
    black_boxes: Option<PathBuf>,
    #[serde(default)]
    defines: BTreeMap<String, String>,
}

/// The map files of one step, with their templates in the order of the module names.
#[derive(Debug)]
pub(crate) struct TechnologyMap {
    pub(crate) files: Vec<MapFile>,
    pub(crate) black_boxes: Option<MapFile>,
    pub(crate) templates: Vec<Template>,
}

impl TechnologyMap {
    pub(crate) fn new(
        files: Vec<MapFile>,
        black_boxes: Option<MapFile>,
    ) -> Result<Self, TechnologyError> {
        let templates = Template::all(&files)?;
        Ok(Self {
            files,
            black_boxes,
            templates,
        })
    }

    /// The template with the name of a cell in one of the files.
    pub(crate) fn template(&self, cell: &str, file: &Path) -> &Template {
        let mut templates = self.templates.iter();
        let template = templates.find(|template| {
            template.header.name == cell && self.files[template.file].path == file
        });
        template.expect("the map file has a module with the name of the cell")
    }
}

/// What a device family offers, read from a directory with a `technology.toml`, the
/// declarations of its cells and the map files that turn generic cells into them.
#[derive(Debug)]
pub struct Technology {
    pub(crate) black_boxes: MapFile,
    pub(crate) cells: Cells,
    pub(crate) maps: BTreeMap<String, TechnologyMap>,
    pub(crate) constructions: Constructions,
    known: Vec<KnownCell>,
    pub(crate) bels: NamedBels,
    timing: BTreeMap<String, CellTiming>,
    luts: LutLibrary,
    cover_luts: LutLibrary,
    digest: Digest,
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
        let lists = |cell: KnownCell| manifest.cells.contains_key(cell.entry());
        if !lists(KnownCell::Lut) {
            return Err(TechnologyError::NoLut);
        }
        if lists(KnownCell::InputPad) != lists(KnownCell::OutputPad) {
            return Err(TechnologyError::OnePad);
        }
        let digest = Digest::of(directory, &manifest)?;
        let black_boxes = directory.join(manifest.black_boxes);
        let black_boxes = MapFile::read(black_boxes, BTreeMap::new(), Role::BlackBoxes)?;
        let facts = BlackBox::all(&black_boxes)?;
        let delays = directory.join(manifest.timing);
        let timing = delay_file::read(&delays, net_delays(&facts)?, &black_boxes, &facts)?;
        let maps = manifest.maps.into_iter().map(|(name, entry)| {
            let files = entry.files.into_iter();
            let files = files
                .map(|file| MapFile::read(directory.join(file), entry.defines.clone(), Role::Map));
            let files = files.collect::<Result<Vec<_>, _>>()?;
            let black_boxes = entry
                .black_boxes
                .map(|file| MapFile::read(directory.join(file), entry.defines, Role::BlackBoxes));
            Ok((name, TechnologyMap::new(files, black_boxes.transpose()?)?))
        });
        let mut maps = maps.collect::<Result<BTreeMap<_, _>, TechnologyError>>()?;
        let real = BlackBoxes {
            file: &black_boxes,
            facts: &facts,
            timing: &timing,
        };
        let Library {
            cells,
            map,
            bels,
            luts,
            cover_luts,
            known,
        } = Cells::find(directory, manifest.cells, real)?;
        maps.insert("cells".into(), map);
        let chained: Vec<_> = cells.links().map(|(cell, _)| cell).collect();
        let constructions = Constructions::read(
            directory,
            &manifest.constructions,
            &manifest.construction_helpers,
            &chained,
        )?;
        Ok(Self {
            black_boxes,
            cells,
            maps,
            constructions,
            known,
            bels,
            timing,
            luts,
            cover_luts,
            digest,
        })
    }

    pub(crate) fn digest(&self) -> &Digest {
        &self.digest
    }

    /// The LUTs in the choice between constructions of an operator.
    pub fn luts(&self) -> &LutLibrary {
        &self.luts
    }

    /// The LUTs in the cover of the logic.
    pub fn cover_luts(&self) -> &LutLibrary {
        &self.cover_luts
    }

    /// The passes from Verilog to the netlist that a placer takes. The map `bels` of the
    /// manifest is the last one, and without it the cells are the BELs already.
    pub fn placeable_pipeline(&self) -> String {
        match self.maps.contains_key(BEL_MAP) {
            true => format!("{MAPPING_PIPELINE},techmap{{map={BEL_MAP}}},canonicalize"),
            false => MAPPING_PIPELINE.to_owned(),
        }
    }

    /// What a chip database says about the cells of the technology. The passes do not use a
    /// cell whose BEL the device lacks, and warn about it.
    pub fn device(&self, database: &ChipDb) -> Result<Device, TechnologyError> {
        let capacity = self.bels.capacity(database)?;
        let memory_sites = self.bels.memory_sites(database)?;
        let bels = device::bel_types(database);
        let missing = self.cells.missing(|bel| !bels.contains(bel));
        let links = self.cells.links();
        let links = links.filter(|(_, link)| bels.contains(link.bel.as_str()));
        let chains = links.map(|(cell, link)| {
            let length = link.longest_chain(cell, database)?;
            Ok((cell.to_owned(), length))
        });
        let chains = chains.collect::<Result<_, TechnologyError>>()?;
        Ok(Device::new(capacity, memory_sites, chains, missing))
    }

    /// The delays of a cell. Every path starts and ends at a cell without them.
    pub(crate) fn timing(&self, cell: &str) -> Option<&CellTiming> {
        self.timing.get(cell)
    }

    /// Whether the technology can map a cell that a pass writes by its name.
    pub(crate) fn describes(&self, cell: KnownCell) -> bool {
        self.known.contains(&cell)
    }

    /// Whether the cell file gives an attribute to a port, or a known cell has it. A cell
    /// that the file does not declare has none.
    pub(crate) fn marks(&self, cell: &str, port: &str, attribute: &str) -> bool {
        if let Some(known) = KnownCell::named(cell) {
            return known.marks(port, attribute);
        }
        let mut cells = self.black_boxes.modules.iter();
        let cell = cells.find(|header| header.name == cell);
        let port = cell.and_then(|cell| cell.port(port));
        port.is_some_and(|port| port.has(attribute))
    }
}

/// The delays of a net of general wires, which one cell gives.
fn net_delays(cells: &BTreeMap<String, BlackBox>) -> Result<NetDelays, TechnologyError> {
    let delays = cells.values().filter_map(|cell| cell.net_delays);
    match delays.collect::<Vec<_>>().as_slice() {
        [delay] => Ok(*delay),
        delays => Err(TechnologyError::NetDelays(delays.len())),
    }
}
