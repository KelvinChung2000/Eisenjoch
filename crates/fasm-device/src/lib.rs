//! FPGA devices read from nextpnr-himbaechel chip databases with FASM names, and the
//! tools that work on them.
//!
//! A [`Device`] answers questions about tiles, wires, PIPs, nodes and sites. [`PipId`] and
//! [`WireId`] are the IDs of the chip database, so a place-and-route tool shares them.

mod compile;
mod device;
mod elaborate;
mod error;
mod evaluate;
mod fault;
mod fill;
mod flat;
mod footprint;
mod hdl_words;
mod layout;
mod lift;
mod macros;
mod names;
mod places;
mod relocation;
mod repr;
mod reserve;
mod route;
mod route_reader;
mod route_writer;
mod steps;
mod stub;
mod upgrade;
mod words;

pub use compile::{Occupancy, compile, diagnose, occupy};
pub use device::{Device, NodeId, SiteId, TileId};
pub use elaborate::elaborate;
pub use error::{DeviceError, LoadError, NameKind, Origin, Unsupported};
pub use evaluate::{
    FlatProgram, Hardware, Kind, LIBRARY, LibraryFunction, LibraryParameter, Meaning, NameMeaning,
    NameUse, NamedValue, Owner, Part, ProgramFault, Reachable, Renamed, Role, Subject, evaluate,
    evaluate_macro, flat_program, name_at, names_at,
};
pub use fasm::{Constant, PipName, SetFeature};
pub use fault::{
    DesignError, Diagnostic, Fault, Location, Named, Obstacle, TableEntry, Through, Via, WireDriver,
};
pub use fill::{RouteOptions, route};
pub use footprint::{Footprint, PortWire, anchors, footprint};
pub use himbaechel_chipdb::chipdb::{ChipDbError, PipId, WireId};
pub use himbaechel_chipdb::fasm_section::{Lut, LutOutput, Setting, SettingKind};
pub use lift::{LiftError, LiftWarning, Lifted, lift};
pub use repr::Repr;
pub use reserve::Keeper;
pub use route::{RouteSearch, Unroutable};
pub use steps::{NextStep, Routing};
pub use stub::{Hdl, stub};
pub use upgrade::upgrade;

/// How a PIP is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PipKind {
    /// Configuration bits select it.
    Programmable,
    /// A permanent connection, without bits.
    Always,
    /// Connected when nothing else drives the destination, without bits.
    Default,
    /// A router hint that two outputs carry the same value, without bits.
    Hint,
    /// The device has the PIP, but the database has no feature for it.
    Undocumented,
}

impl PipKind {
    /// Whether the PIP has no bits but the database knows it.
    pub fn is_pseudo(self) -> bool {
        matches!(self, Self::Always | Self::Default | Self::Hint)
    }
}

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

/// Whether a site pin drives its wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PinDirection {
    Input,
    Output,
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
