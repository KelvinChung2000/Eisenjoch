//! The chip database of nextpnr-himbaechel, as the reader that Eisenjoch shares with fasm-toolkit
//! gives it, with the FABulous records, the routing graph and the routing templates that
//! Eisenjoch needs.

mod database;
mod fabulous;
mod graph;
mod node_map;
pub mod tile_template;

mod reader {
    pub use himbaechel_chipdb::chipdb::*;
}

pub use database::ChipDb;
pub use fabulous::{
    BelExtraDataPod, BelPinFlagPod, CellPortPod, ChipExtraDataPod, PackingRulePod, PseudoPip,
    UnknownPipFlags,
};
pub use graph::{ArcClass, NodeId, PipArc, RoutingGraph, TileArcs};
pub use himbaechel_chipdb::fasm_section;
pub use node_map::NodeMap;
pub use reader::*;
pub use tile_template::{
    port_key, span_bucket_of, Side, TileLocalWs, TileTypeTemplate, PIP_BASE_COST_INT,
};

#[cfg(feature = "test-utils")]
pub mod testutil;
