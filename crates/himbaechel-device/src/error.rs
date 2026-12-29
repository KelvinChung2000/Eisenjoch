use crate::name::{PipName, is_name, is_pin_name, is_site_name, is_wire_name};
use crate::repr::Repr;
use derive_more::Display;
use himbaechel_chipdb::chipdb::ChipDbError;
use std::path::PathBuf;
use strum::IntoStaticStr;
use thiserror::Error;

/// Where a chip database came from.
#[derive(Debug, Clone, PartialEq, Eq, Display)]
pub enum Origin {
    #[display("{}", _0.display())]
    File(PathBuf),
    #[display("the chip database")]
    Bytes,
}

/// What a name in a chip database belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Display)]
#[display(rename_all = "lowercase")]
pub enum NameKind {
    Tile,
    Site,
    #[display("site type")]
    SiteType,
    Pin,
    Wire,
    #[display("LUT")]
    Lut,
    #[display("LUT output")]
    LutOutput,
    Setting,
    Option,
}

impl NameKind {
    pub(crate) fn accepts(self, name: &str) -> bool {
        match self {
            Self::Site | Self::Setting => is_site_name(name),
            Self::Pin => is_pin_name(name),
            Self::Wire => is_wire_name(name),
            Self::Tile | Self::SiteType | Self::Lut | Self::LutOutput => is_name(name),
            Self::Option => !name.contains('\n'),
        }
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
        "{origin}: the {kind} name {} is not valid. A name starts with a letter and has only \
         letters, digits and '_'. The name of a pin or a wire can have indices, such as [0]. The \
         name of a site, a setting or a wire can join such names with dots. The name of an option can be any text on one line. Correct the chip database \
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

/// A query that the device cannot answer.
#[derive(Debug, Clone, PartialEq, Eq, Error, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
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
    #[strum(transparent)]
    Unsupported(#[from] Unsupported),
}

/// The device has the thing asked about, but no way to configure it is known.
#[derive(Debug, Clone, PartialEq, Eq, Error, IntoStaticStr)]
#[strum(serialize_all = "kebab-case")]
pub enum Unsupported {
    #[error("the database has no feature for PIP {}", .pip)]
    UndocumentedPip { pip: PipName },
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
