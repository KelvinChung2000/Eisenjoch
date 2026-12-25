mod map_file;
pub(crate) mod memory_library;
pub(crate) mod multiplier;
pub(crate) mod shift_register;
pub(crate) mod template;
mod timing;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Deserialize;

pub(crate) use map_file::{MapFile, ModuleHeader};
pub(crate) use timing::{CellDelays, CellTiming, Delays};

use crate::description::{DescriptionError, Descriptions, Entry};
use crate::register_type::RegisterType;
use crate::target::{CarryChain, LutLibrary, NarrowArithmetic};
use memory_library::MemoryLibrary;
use multiplier::MultiplierBlock;
use shift_register::ShiftRegister;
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
    #[error("{}:{line}: {complaint}", path.display())]
    MemoryLibrary {
        path: PathBuf,
        line: usize,
        complaint: String,
    },
    #[error("No memory library tests the condition `{condition}`. Remove it from the manifest.")]
    UnusedCondition { condition: String },
    #[error("Pattern `{pattern}` matches no flip-flop or latch that circt-ir makes. Use the types $_DFF_*, $_DFFE_*, $_SDFF_*, $_SDFFE_*, $_SDFFCE_* and $_DLATCH_* of Yosys without a separate set pin.")]
    RegisterPattern { pattern: String },
    #[error("`{values}` is not a set of initial values for `{pattern}`. Use 0, 1 or 01.")]
    InitialValues { pattern: String, values: String },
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
    carry_chain: CarryChain,
    #[serde(default)]
    timing: Timing,
    #[serde(default)]
    maps: BTreeMap<String, MapEntry>,
    #[serde(default)]
    registers: BTreeMap<String, String>,
    pads: Option<Pads>,
    clock_buffer: Option<Buffer>,
    memories: Option<MemoryEntry>,
    multiplier: Option<MultiplierBlock>,
    shift_register: Option<ShiftRegister>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MemoryEntry {
    libraries: Vec<PathBuf>,
    #[serde(default)]
    conditions: BTreeSet<String>,
    costs: MemoryCosts,
}

/// What it costs to hold or to reach a memory in logic, in the unit of the costs in
/// the memory libraries.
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

/// A register type that the technology has, and the initial values that it can take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LegalRegister {
    pub(crate) kind: RegisterType,
    pub(crate) starts_low: bool,
    pub(crate) starts_high: bool,
}

/// The map files of one step, with their templates in the order of the module names.
/// A technology without memory cells or described cells has empty maps for them.
#[derive(Debug, Default)]
pub(crate) struct TechnologyMap {
    pub(crate) files: Vec<MapFile>,
    pub(crate) templates: Vec<Template>,
}

/// The memory cells of the technology, and the cost of memories without them.
#[derive(Debug)]
pub(crate) struct Memories {
    pub(crate) library: MemoryLibrary,
    pub(crate) costs: MemoryCosts,
}

/// What a device family offers, read from a directory with a `technology.toml`, the
/// declarations of its cells and the map files that turn generic cells into them.
#[derive(Debug)]
pub struct Technology {
    pub(crate) cells: MapFile,
    pub(crate) descriptions: Descriptions,
    pub(crate) maps: BTreeMap<String, TechnologyMap>,
    pub(crate) registers: Vec<LegalRegister>,
    pub(crate) pads: Option<Pads>,
    pub(crate) clock_buffer: Option<Buffer>,
    pub(crate) memories: Option<Memories>,
    pub(crate) multiplier: Option<MultiplierBlock>,
    pub(crate) shift_register: Option<ShiftRegister>,
    pub(crate) narrow_arithmetic: NarrowArithmetic,
    pub(crate) carry_chain: CarryChain,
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
        let memories = manifest.memories.map(|entry| {
            let files = entry.libraries.iter().map(|file| directory.join(file));
            let library = MemoryLibrary::read(&files.collect::<Vec<_>>(), &entry.conditions)?;
            Ok(Memories {
                library,
                costs: entry.costs,
            })
        });
        let mut maps = maps.collect::<Result<BTreeMap<_, _>, TechnologyError>>()?;
        if memories.is_none() {
            maps.entry("memories".into()).or_default();
        }
        if manifest.multiplier.is_none() {
            maps.entry("multipliers".into()).or_default();
        }
        let read = |path| MapFile::read(path, BTreeMap::new());
        let (descriptions, files) = Descriptions::find(directory, manifest.descriptions, read)?;
        let templates = Template::all(&files)?;
        maps.insert("cells".into(), TechnologyMap { files, templates });
        if manifest.shift_register.is_none() {
            maps.entry("shift_registers".into()).or_default();
        }
        Ok(Self {
            descriptions,
            memories: memories.transpose()?,
            multiplier: manifest.multiplier,
            shift_register: manifest.shift_register,
            maps,
            registers: legal_registers(&manifest.registers)?,
            pads: manifest.pads,
            clock_buffer: manifest.clock_buffer,
            narrow_arithmetic: manifest.narrow_arithmetic,
            carry_chain: manifest.carry_chain,
            timing: manifest.timing.of_cells(&cells)?,
            luts: manifest.luts,
            cells,
        })
    }

    pub fn luts(&self) -> &LutLibrary {
        &self.luts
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

fn legal_registers(
    patterns: &BTreeMap<String, String>,
) -> Result<Vec<LegalRegister>, TechnologyError> {
    let mut legal = Vec::new();
    for (pattern, values) in patterns {
        let (starts_low, starts_high) = match values.as_str() {
            "0" => (true, false),
            "1" => (false, true),
            "01" => (true, true),
            _ => {
                return Err(TechnologyError::InitialValues {
                    pattern: pattern.clone(),
                    values: values.clone(),
                })
            }
        };
        let unmatched = || TechnologyError::RegisterPattern {
            pattern: pattern.clone(),
        };
        let matcher = glob::Pattern::new(pattern).map_err(|_| unmatched())?;
        let known = legal.len();
        let kinds = RegisterType::all().filter(|kind| matcher.matches(&kind.to_string()));
        legal.extend(kinds.map(|kind| LegalRegister {
            kind,
            starts_low,
            starts_high,
        }));
        if legal.len() == known {
            return Err(unmatched());
        }
    }
    Ok(legal)
}
