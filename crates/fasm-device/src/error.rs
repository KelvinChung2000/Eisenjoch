use crate::repr::Repr;
use fasm::{PipName, Version};
use himbaechel_chipdb::chipdb::ChipDbError;
use std::fmt::{self, Display, Formatter};
use std::path::PathBuf;
use thiserror::Error;

/// Where a chip database came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    File(PathBuf),
    Bytes,
}

impl Display for Origin {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(path) => path.display().fmt(f),
            Self::Bytes => f.write_str("the chip database"),
        }
    }
}

/// What a name in a chip database belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameKind {
    Tile,
    Site,
    SiteType,
    Pin,
    Wire,
    Lut,
    LutOutput,
    Setting,
    Option,
}

impl NameKind {
    pub(crate) fn accepts(self, name: &str) -> bool {
        match self {
            Self::Site | Self::Setting => fasm::is_site_name(name),
            Self::Tile | Self::SiteType | Self::Pin | Self::Wire | Self::Lut | Self::LutOutput => {
                fasm::is_name(name)
            }
            Self::Option => !name.contains('\n'),
        }
    }
}

impl Display for NameKind {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Tile => "tile",
            Self::Site => "site",
            Self::SiteType => "site type",
            Self::Pin => "pin",
            Self::Wire => "wire",
            Self::Lut => "LUT",
            Self::LutOutput => "LUT output",
            Self::Setting => "setting",
            Self::Option => "option",
        })
    }
}

/// A chip database that gives no device.
#[derive(Debug, Error)]
pub enum LoadError {
    #[error("{origin}: {source}")]
    ChipDb { origin: Origin, source: ChipDbError },
    #[error("{origin} has no FASM section. Regenerate it with FASM names.")]
    NoFasmSection { origin: Origin },
    #[error(
        "{origin}: FASM++ cannot write the {kind} name {}. A name starts with a letter and has \
         only letters, digits and '_'. The name of a site or a setting can join such names with \
         dots. The name of an option can be any text on one line. Correct the chip database \
         generator.",
        Repr(.name)
    )]
    UnwritableName {
        origin: Origin,
        kind: NameKind,
        name: String,
    },
}

fn known_names(kind: &str, known: &[String]) -> String {
    match known {
        [] => format!("It has no {kind}"),
        _ => format!("Its {kind} are {}", known.join(", ")),
    }
}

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
    #[error("the device has no Bel {}", Repr(.name))]
    UnknownSite { name: String },
    #[error("Bel {site} has no routable pin {}", Repr(.name))]
    UnknownPin { site: String, name: String },
    #[error("Bel {site} has no LUT {}. {}", Repr(.name), known_names("LUTs", .known))]
    UnknownLut {
        site: String,
        name: String,
        known: Vec<String>,
    },
    #[error("Bel {site} has no setting {}. {}", Repr(.name), known_names("settings", .known))]
    UnknownSetting {
        site: String,
        name: String,
        known: Vec<String>,
    },
    #[error(transparent)]
    Unsupported(#[from] Unsupported),
}

impl DeviceError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::UnknownTile { .. } => "unknown-tile",
            Self::UnknownWire { .. } => "unknown-wire",
            Self::UnknownPip { .. } => "unknown-pip",
            Self::UnknownFeature { .. } => "unknown-feature",
            Self::UnknownBit { .. } => "unknown-bit",
            Self::UnknownSite { .. } => "unknown-site",
            Self::UnknownPin { .. } => "unknown-pin",
            Self::UnknownLut { .. } => "unknown-lut",
            Self::UnknownSetting { .. } => "unknown-setting",
            Self::Unsupported(Unsupported::UndocumentedPip { .. }) => "undocumented-pip",
            Self::Unsupported(Unsupported::UnknownSitePrefix { .. }) => "unknown-site-prefix",
            Self::Unsupported(Unsupported::UnknownRouteThrough { .. }) => "unknown-route-through",
        }
    }
}

/// The device has the thing asked about, but no way to configure it is known.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Unsupported {
    #[error("the database has no feature for PIP {}", .pip.text(*.version))]
    UndocumentedPip { pip: PipName, version: Version },
    #[error(
        "the feature prefix of {site_type} Bels such as {site} is not known. Write the features \
         on lines of their own, with their full names"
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

impl Unsupported {
    /// The same answer with its names as a design of `version` writes them.
    pub(crate) fn written_in(self, version: Version) -> Self {
        match self {
            Self::UndocumentedPip { pip, .. } => Self::UndocumentedPip { pip, version },
            other => other,
        }
    }
}
