mod accumulation;
mod cell;
mod contents;
mod context;
mod costs;
mod cycle;
mod demanded_bits;
mod description;
mod estimate;
mod ffi;
mod fold;
mod json;
mod known_bits;
mod latch;
mod logic;
mod lower;
mod netlist;
mod operation;
mod partial_products;
mod pass;
mod passes;
mod polarity;
mod product;
mod reachable_bits;
mod residue;
mod rewrite;
mod shift_add;
mod sv_elab;
mod target;
mod technology;
mod threads;
mod timing;
mod view;
mod wiring;
mod word;

use std::path::{Path, PathBuf};

pub use context::{Context, Module, VerilogSources};
pub use costs::{CostFileError, TechnologyCosts};
pub use description::DescriptionError;
pub use json::{UnmappedOp, UnmappedOps};
pub use operation::{Location, Value};
pub use pass::PassInfo;
pub use passes::{DEFAULT_PIPELINE, MAPPING_PIPELINE, PASSES};
pub use residue::{Residue, ResidueCause, Residues};
pub use sv_elab::BRIDGE_VARIABLE;
pub use target::{
    AddedLogic, BlockKind, Blocks, Capacity, Choice, Cost, Delay, Delays, Device, Dsp, DspDelays,
    DspId, Extent, LutCost, LutLibrary, LutLibraryError, Multiplier, Picoseconds, Read, Resources,
    Sites, TargetCosts,
};
pub use technology::{DelayFault, Technology, TechnologyError};
pub use view::{
    Aggregate, ClockLevel, Constant, Contents, Direction, HwModule, Memory, MemoryRead,
    MemoryReadWrite, MemoryWrite, NoSingleTop, Op, OpKind, Port, Predicate, ReadUnderWrite,
    Register, Reset, ResetKind, Type, UnionField, WriteUnderWrite,
};

use ffi::Api;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Dialect(#[from] eisenjoch_db::dialect::WriteError),
    #[error("cannot resolve CIRCT prefix {path:?}: {source}. Pass the directory of an unpacked circt-full-shared release.")]
    Prefix {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("CIRCT is already loaded from {loaded:?}. Load {requested:?} in another process.")]
    SecondPrefix { loaded: PathBuf, requested: PathBuf },
    #[error("cannot load CIRCT library {path:?}: {source}. Pass the directory of an unpacked circt-full-shared release.")]
    Library {
        path: PathBuf,
        source: libloading::Error,
    },
    #[error("CIRCT has no entry point {symbol}: {source}. Use release firtool-1.166.1.")]
    EntryPoint {
        symbol: &'static str,
        source: libloading::Error,
    },
    #[error("EISENJOCH_SV_ELAB is not set. Set it to the path of libeisenjoch-sv-elab.so, which the eisenjoch-synth section of README.md shows how to build.")]
    BridgeUnset,
    #[error("cannot load the sv-elab library {path:?}: {source}. Build it again as the eisenjoch-synth section of README.md shows.")]
    Bridge {
        path: PathBuf,
        source: libloading::Error,
    },
    #[error("sv-elab rejected the sources. Correct them and import again.\n{0}")]
    Import(String),
    #[error("cannot write {path:?}: {source}. Set TMPDIR to a directory with free space.")]
    Temporary {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("MLIR rejected the IR. Correct it and parse again.\n{0}")]
    Parse(String),
    #[error("pass pipeline `{pipeline}` failed. Correct the pipeline or the op that it names.\n{diagnostics}")]
    Passes {
        pipeline: String,
        diagnostics: String,
    },
    #[error("A module instantiates itself. Remove the recursive instance.")]
    RecursiveInstance,
    #[error("CIRCT cannot export the module to Verilog.\n{0}")]
    Export(String),
    #[error("{0}")]
    Residue(Residues),
    #[error("{0}")]
    Unmapped(UnmappedOps),
    #[error(transparent)]
    NoSingleTop(#[from] NoSingleTop),
    #[error(transparent)]
    Technology(#[from] TechnologyError),
    #[error(transparent)]
    Description(#[from] DescriptionError),
    #[error(transparent)]
    CostFile(#[from] CostFileError),
    #[error("The mapping of small designs does not show the costs of the technology. {0}")]
    Costs(Box<Self>),
    #[error("Cell `{cell}` has no timing, and the costs need it. Add the cell to the SDF file that `timing` in the manifest names.")]
    NoTiming { cell: String },
    #[error("The costs come from a device that has other cells of the technology. Measure them on this device.")]
    OtherCells,
    #[error("{0}")]
    Sample(String),
}

pub struct Circt {
    api: &'static Api,
}

impl Circt {
    /// Loads the CIRCT release unpacked at `prefix`. It stays loaded until the
    /// process exits, and one process can load one release only.
    ///
    /// # Safety
    /// The release must be trusted and implement the C API of firtool-1.166.1.
    pub unsafe fn load(prefix: &Path) -> Result<Self, Error> {
        let prefix = prefix.canonicalize().map_err(|source| Error::Prefix {
            path: prefix.to_owned(),
            source,
        })?;
        let api = unsafe { Api::load(&prefix) }?;
        Ok(Self { api })
    }
}
