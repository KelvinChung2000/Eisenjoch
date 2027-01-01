//! The chip database of nextpnr-himbaechel, as the reader `himbaechel-chipdb` gives it, with the
//! routing graph and the routing templates that Eisenjoch needs.

mod database;
mod device_map;
mod fabulous;
mod graph;
mod node_map;
pub mod tile_template;

pub use database::{compiled_constids, ChipDb};
pub use device_map::{DeviceId, DeviceMap, DeviceSet};
pub use fabulous::{with_fabulous_device_section, FabulousSectionError};
pub use graph::{ArcClass, ArcFilter, Direction, EveryArc, NodeId, PipArc, RoutingGraph};
pub use himbaechel_chipdb::chipdb::{
    parse_constids_inc, BelDataPod, BelId, BelPinPod, CellPinRegArcPod, ChipDbError, FormatVersion,
    Loc, NameError, NameKind, NodeTimingPod, PackageError, PackageSites, Pad, PipDataPod, PipId,
    PipTimingPod, RegArcInfo, RelPtr, RelSlice, SpeedGradePod, TimingClass, TimingValue, WireId,
    XilinxSite, NOTIONAL_PIP_DELAY,
};
pub use himbaechel_chipdb::{device_section, fasm_section};
pub use node_map::NodeMap;
pub use tile_template::{
    port_key, span_bucket_of, Side, TileLocalWs, TileTypeTemplate, PIP_BASE_COST_INT,
};

#[cfg(feature = "test-utils")]
pub use himbaechel_chipdb::chipdb::fabric;
#[cfg(feature = "test-utils")]
pub mod testutil;
