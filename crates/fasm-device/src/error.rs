use crate::repr::Repr;
use thiserror::Error;

/// A query that the device cannot answer. The text matches fasm-toolkit's Python
/// messages, which quote names as Python does.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DeviceError {
    #[error("the device has no tile {}", Repr(.name))]
    UnknownTile { name: String },
    #[error("tile {tile} has no wire {}", Repr(.name))]
    UnknownWire { tile: String, name: String },
    #[error("the device has no PIP from {from} to {to}")]
    UnknownPip { from: String, to: String },
    #[error("tile type {tile_type} has no feature {} (from {feature})", Repr(.name))]
    UnknownFeature {
        tile_type: String,
        name: String,
        feature: String,
    },
    #[error("feature {feature} has no bit {bit}")]
    UnknownBit { feature: String, bit: u64 },
    #[error("the device has no site {}", Repr(.name))]
    UnknownSite { name: String },
    #[error("site {site} has no routable pin {}", Repr(.name))]
    UnknownPin { site: String, name: String },
    #[error("the database has no feature for PIP {name}")]
    UndocumentedPip { name: String },
    #[error(
        "the feature prefix of {site_type} sites such as {site} is not known. Write the \
         features with their full names outside the instance"
    )]
    UnknownSitePrefix { site_type: String, site: String },
    #[error(
        "no configuration is known for a route through {site_type} {site} from {entry} to {exit}"
    )]
    UnknownRouteThrough {
        site_type: String,
        site: String,
        entry: String,
        exit: String,
    },
}

impl DeviceError {
    /// Whether the device has the thing asked about but cannot configure it.
    pub fn is_unsupported(&self) -> bool {
        matches!(
            self,
            Self::UndocumentedPip { .. }
                | Self::UnknownSitePrefix { .. }
                | Self::UnknownRouteThrough { .. }
        )
    }
}
