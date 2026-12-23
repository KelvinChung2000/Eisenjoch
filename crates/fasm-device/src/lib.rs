//! FPGA devices read from nextpnr-himbaechel chip databases with FASM names.
//!
//! A [`Device`] answers questions about tiles, wires, PIPs, nodes and sites. [`PipId`] and
//! [`WireId`] are the IDs of the chip database, so a place-and-route tool shares them.

mod device;
mod error;
mod name_index;
mod repr;

pub use device::{Device, FeatureId, NodeId, PinId, SiteId, Through, TileId};
pub use error::{DeviceError, LoadError, NameKind, Origin, Unsupported};
pub use fasm::{Constant, PipName, SetFeature};
pub use himbaechel_chipdb::chipdb::{ChipDbError, PipId, WireId};
pub use himbaechel_chipdb::fasm_section::{
    Lut, LutOutput, PinDirection, PipKind, Setting, SettingKind,
};
pub use repr::Repr;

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
