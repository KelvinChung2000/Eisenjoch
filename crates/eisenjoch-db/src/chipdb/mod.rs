//! The chip database of nextpnr-himbaechel, as the reader `himbaechel-chipdb` gives it, with the
//! FABulous records, the routing graph and the routing templates that Eisenjoch needs.

mod database;
mod fabulous;
mod graph;
mod node_map;
pub mod tile_template;

pub use database::{compiled_constids, ChipDb};
pub use fabulous::{
    BelExtraDataPod, BelPinFlagPod, CellPortPod, ChipExtraDataPod, PackingRulePod, PseudoPip,
    UnknownPipFlags,
};
pub use graph::{ArcClass, NodeId, PipArc, RoutingGraph, TileArcs};
pub use himbaechel_chipdb::chipdb::{
    parse_constids_inc, BelDataPod, BelId, BelPinPod, CellPinRegArcPod, ChipDbError, FormatVersion,
    Loc, NameError, NameKind, NodeTimingPod, PackageError, PackageSites, Pad, PipDataPod, PipId,
    PipTimingPod, RegArcInfo, RelPtr, RelSlice, SiteKey, SpeedGradePod, TileTypePod,
    TileWireDataPod, TimingClass, TimingValue, WireId, XilinxSite, NOTIONAL_PIP_DELAY,
    XILINX_UARCH,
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
