//! The [`Context`]: chip database, design netlist, and the placement and routing state
//! binding BELs, wires and pips to cells and nets.

mod arch_api;
mod buckets;
mod core;
mod dedicated_wires;
mod definition;
mod device;
mod luts;
mod modes;
mod modulo;
mod occupancy;
mod reachability;
mod rng;
mod shared_wires;
mod site_router;
mod sole_drivers;
mod storage;
mod timing;
mod timing_variants;
mod views;

pub use crate::metrics::{ResourceRow, UtilizationReport};
pub use arch_api::{BoolSettingError, PinWireFault};
#[cfg(test)]
pub(crate) use buckets::example_context;
pub use buckets::BucketGrid;
pub(crate) use dedicated_wires::{meets_general_routing, Direction, MOST_DEDICATED_WIRES};
pub use definition::{ArchValidityCheck, Context};
pub(crate) use device::{
    Constant, ConstantDriver, LutBel, LutHalf, PipClass, SitePlace, SiteRegister,
};
pub use luts::fixup_lut_pairs;
pub(crate) use luts::LutPorts;
pub use modes::ModeRules;
pub use modulo::{ContextLayoutError, ModuloSharing};
pub use occupancy::{BelBindError, BelLocation};
pub use reachability::Reachability;
pub use rng::DeterministicRng;
pub use shared_wires::shared_wire_rule;
pub use site_router::SiteRouter;
pub use sole_drivers::SoleDriverRules;
pub use timing_variants::MissingTimingVariant;
pub use views::{Bel, BelPin, Cell, Net, Pip, Wire};
