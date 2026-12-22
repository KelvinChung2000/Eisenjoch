//! The typed interface through which tools read device data, and the tools that
//! need only that interface.
//!
//! [`Routing`] covers tiles, wires, PIPs and nodes, and [`Sites`] adds sites. Each
//! device picks its own ID types, so a place-and-route tool keeps its IDs.
//! [`Device`] is the one that a chip database with FASM names gives.

mod compile;
mod device;
mod error;
mod lift;
mod names;
mod repr;
mod route;

pub use compile::{DesignError, Diagnostic, Fault, Occupancy, WireDriver, compile, occupy};
pub use device::{Device, NodeId, SiteId, TileId};
pub use error::{DeviceError, LoadError, Origin, Unsupported};
pub use fasm::{Constant, PipName, SetFeature};
pub use himbaechel_chipdb::chipdb::{PipId, WireId};
pub use lift::{LiftError, LiftWarning, Lifted, lift};
pub use repr::Repr;
pub use route::{RouteSearch, Unroutable};

use std::fmt::Debug;
use std::hash::Hash;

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
pub enum Target<Pip, Tile> {
    Pip(Pip),
    /// A known feature that is not a PIP, such as `SLICEM_X0.AFF.ZINI`.
    TileFeature {
        tile: Tile,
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
pub struct SitePin<Site> {
    pub site: Site,
    pub name: String,
    pub direction: PinDirection,
}

/// A feature that `site` calls `name`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SiteFeature<Site> {
    pub site: Site,
    pub name: String,
}

/// The bound every ID type meets. Order follows the device's own numbering.
pub trait Id: Copy + Eq + Ord + Hash + Debug {}

impl<T: Copy + Eq + Ord + Hash + Debug> Id for T {}

/// Tiles, wires, PIPs and nodes. A name the device lacks is a [`DeviceError`].
pub trait Routing {
    type Tile: Id;
    type Wire: Id;
    type Pip: Id;
    /// Wires joined across tiles share a node.
    type Node: Id;

    /// The part, such as `xc7a35tcsg324-1`.
    fn part(&self) -> &str;

    fn tile(&self, name: &str) -> Result<Self::Tile, DeviceError>;

    fn wire(&self, tile: Self::Tile, name: &str) -> Result<Self::Wire, DeviceError>;

    /// Each direction of a bidirectional PIP has its own ID.
    fn pip(&self, source: Self::Wire, destination: Self::Wire) -> Result<Self::Pip, DeviceError>;

    fn kind(&self, pip: Self::Pip) -> PipKind;

    /// The feature that names `pip`. Fails for a [`PipKind::Undocumented`] PIP.
    fn feature(&self, pip: Self::Pip) -> Result<SetFeature, Unsupported>;

    /// What `feature` configures. Fails unless every addressed bit exists.
    fn resolve(&self, feature: &SetFeature) -> Result<Target<Self::Pip, Self::Tile>, DeviceError>;

    /// The source and destination of `pip`.
    fn endpoints(&self, pip: Self::Pip) -> (Self::Wire, Self::Wire);

    fn node(&self, wire: Self::Wire) -> Self::Node;

    /// The PIPs that `node` can drive, in every tile it crosses.
    fn downhill(&self, node: Self::Node) -> Vec<Self::Pip>;

    /// The PIPs that can drive `node`, in every tile it crosses.
    fn uphill(&self, node: Self::Node) -> Vec<Self::Pip>;

    fn pip_name(&self, pip: Self::Pip) -> PipName;

    /// Whether `pip` may need more than its [`Routing::configuration`]. The global
    /// clock network has features that switch on whole rows or columns.
    fn is_clock_pip(&self, pip: Self::Pip) -> bool;

    /// The features that switch `pip` on. Fails if `pip` passes through a site in a
    /// way whose features are not known.
    fn configuration(&self, pip: Self::Pip) -> Result<Vec<SetFeature>, Unsupported>;
}

/// Sites, their pins and the routes through them.
pub trait Sites: Routing {
    type Site: Id;

    /// The site called `name`, such as `SLICE_X64Y50`.
    fn site(&self, name: &str) -> Result<Self::Site, DeviceError>;

    fn site_name(&self, site: Self::Site) -> &str;

    /// The type of `site`, such as `SLICEM`.
    fn site_type(&self, site: Self::Site) -> &str;

    /// The wire at the pin called `name` of `site`.
    fn pin(&self, site: Self::Site, name: &str) -> Result<Self::Wire, DeviceError>;

    /// The site pins on `node`.
    fn pins(&self, node: Self::Node) -> Vec<SitePin<Self::Site>>;

    /// The constant that a tie-off site drives onto `wire`, if any.
    fn tie_off(&self, wire: Self::Wire) -> Option<Constant>;

    /// The full name of the feature that `site` calls `name`. Fails for a site type
    /// whose prefix is not known.
    fn site_feature(&self, site: Self::Site, name: &str) -> Result<String, Unsupported>;

    /// The site feature with the full name `name`, if a site has it.
    fn find_site_feature(&self, name: &str) -> Option<SiteFeature<Self::Site>>;

    /// The site that `pip` passes through, if any.
    fn site_through(&self, pip: Self::Pip) -> Option<Self::Site>;
}
