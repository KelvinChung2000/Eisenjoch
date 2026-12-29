//! The [`Context`]: chip database, design netlist, and the placement and routing state
//! binding BELs, wires and pips to cells and nets.

mod arch_api;
mod buckets;
mod core;
mod definition;
mod fabulous_pins;
mod modes;
mod modulo;
mod occupancy;
mod reachability;
mod rng;
mod shared_wires;
mod site_inputs;
mod site_links;
mod site_model;
mod site_router;
mod sole_drivers;
mod storage;
mod timing;
mod timing_variants;
mod views;
mod xc7_lut;

pub use crate::chipdb::XILINX_UARCH;
pub use crate::metrics::{ResourceRow, UtilizationReport};
pub use arch_api::{BoolSettingError, PinWireFault};
#[cfg(test)]
pub(crate) use buckets::example_context;
pub use buckets::BucketGrid;
pub use definition::{ArchValidityCheck, Context};
pub use fabulous_pins::FabulousPinRules;
pub use modes::ModeRules;
pub use modulo::{ContextLayoutError, ModuloSharing};
pub use occupancy::{BelBindError, BelLocation};
pub use reachability::Reachability;
pub use rng::DeterministicRng;
pub use shared_wires::shared_wire_rule;
pub use site_inputs::{BucketPin, InputNeed, InputPool, SiteInputs};
pub use site_links::{SiteLink, SiteLinks};
pub(crate) use site_model::{lut_permutation_pip, site_of_pip, XilinxPipClass};
pub use site_model::{RoutingBel, RoutingInput, SiteModel, SiteWire};
pub use site_router::SiteRouter;
pub use sole_drivers::SoleDriverRules;
pub use timing_variants::MissingTimingVariant;
pub use views::{Bel, BelPin, Cell, Net, Pip, Wire};
pub use xc7_lut::fixup_lut_pairs;
pub(crate) use xc7_lut::{LutBel, LutPorts, LUT_CELL_TYPE};
