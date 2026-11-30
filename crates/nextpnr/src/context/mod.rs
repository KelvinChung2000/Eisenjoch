//! Central context struct and architecture API for the nextpnr-rust FPGA
//! place-and-route tool.
//!
//! The [`Context`] ties together the read-only chip database ([`ChipDb`]) with the
//! mutable design netlist ([`Design`]), and maintains the placement and routing
//! state maps that track which hardware resources (bels, wires, pips) are bound
//! to which design elements (cells, nets).
//!
//! All placer, router, and timing code operates through the `Context`.

mod arch_api;
mod buckets;
mod core;
mod definition;
mod occupancy;
mod rng;
mod shared_wires;
mod site_router;
mod storage;
mod timing;
mod views;

pub use crate::metrics::{ResourceRow, UtilizationReport};
pub use arch_api::BoundingBox;
#[cfg(test)]
pub(crate) use buckets::example_context;
pub use buckets::BucketGrid;
pub use definition::{ArchValidityCheck, Context};
pub use occupancy::{BelBindError, BelLocation};
pub use rng::DeterministicRng;
pub use shared_wires::shared_wire_rule;
pub use site_router::{site_routing_rule, XILINX_UARCH};
pub use views::{
    Bel, BelPin, BelPinView, Cell, CellPinView, ChipView, IdStringView, Net, Pip, PlacementView,
    TileView, Wire,
};
