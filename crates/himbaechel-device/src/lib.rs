//! FPGA devices read from nextpnr-himbaechel chip databases with FASM names.
//!
//! A [`Device`] answers questions about tiles, wires, PIPs, nodes and sites. [`PipId`] and
//! [`WireId`] are the IDs of the chip database, so a place-and-route tool shares them.

mod device;
mod error;
mod name;
mod name_index;
mod repr;
mod search;

pub use device::{Device, FeatureBits, FeatureId, NodeId, PinId, SiteId, Through, TileId};
pub use error::{DeviceError, LoadError, NameKind, Origin, Unsupported};
pub use himbaechel_chipdb::chipdb::{ChipDbError, PipId, WireId};
pub use himbaechel_chipdb::fasm_section::{
    Constant, Lut, LutOutput, PinDirection, PipKind, Setting, SettingKind,
};
pub use name::{PipName, WireName, is_name, is_pin_name, is_site_name, is_wire_name};
pub use repr::Repr;
pub use search::{RouteSearch, SearchError, SearchSpace, WholeDevice};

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
