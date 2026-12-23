//! FPGA devices read from nextpnr-himbaechel chip databases with FASM names, and the
//! tools that work on them.
//!
//! A [`Device`] answers questions about tiles, wires, PIPs, nodes and sites. [`PipId`] and
//! [`WireId`] are the IDs of the chip database, so a place-and-route tool shares them.

mod bits;
mod compile;
mod device;
mod error;
mod evaluate;
mod fault;
mod flat;
mod hdl_words;
mod lift;
mod macros;
mod name_index;
mod occupancy;
mod physical;
mod placement;
mod prepare;
mod prohibit;
mod repr;
mod route;
mod route_reader;
mod route_writer;
mod router;
mod search;
mod settings;
mod source;
mod stub;
mod unknown;
mod words;

pub use compile::{compile, diagnose, occupy};
pub use device::{Device, NodeId, SiteId, TileId};
pub use error::{DeviceError, LoadError, NameKind, Origin, Unsupported};
pub use evaluate::{
    FlatProgram, Hardware, Kind, LIBRARY, LibraryFunction, LibraryParameter, Meaning, NameMeaning,
    NameUse, NamedValue, Offset, Owner, ProgramFault, Reachable, Renamed, Role, Subject, evaluate,
    flat_program, name_at, names_at,
};
pub use fasm::{Constant, PipName, SetFeature};
pub use fault::{
    DesignError, Diagnostic, Fault, Location, Obstacle, TableEntry, Through, Via, WireDriver,
};
pub use himbaechel_chipdb::chipdb::{ChipDbError, PipId, WireId};
pub use himbaechel_chipdb::fasm_section::{
    Lut, LutOutput, PinDirection, PipKind, Setting, SettingKind,
};
pub use lift::{LiftError, LiftWarning, Lifted, lift};
pub use macros::{Footprint, PortWire, anchors, footprint};
pub use occupancy::Occupancy;
pub use physical::{NetDriver, PhysicalCell, PhysicalNet, PhysicalNetlist, assemble};
pub use route::{RouteOptions, route};
pub use search::{RouteSearch, Unroutable};
pub use source::{ReadError, WrittenDesign, load_design, write_design};
pub use stub::{Hdl, stub};

/// What a feature configures.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    Pip(PipId),
    /// A known feature that is not a PIP, such as `SLICEM_X0.AFF.ZINI`.
    TileFeature {
        tile: TileId,
        name: String,
    },
}

/// A pin of a site.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SitePin {
    pub site: SiteId,
    pub name: String,
    pub direction: PinDirection,
}

/// A feature that `site` calls `name`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SiteFeature {
    pub site: SiteId,
    pub name: String,
}
