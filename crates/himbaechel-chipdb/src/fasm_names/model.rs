use indexmap::IndexMap;
use serde::Deserialize;

use super::{Constant, Feature, LutOutput, PinDirection, PipKind};

/// `known_ids` holds the strings of the generator's `constids.inc`, in file order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FasmNames {
    pub known_ids: Vec<String>,
    /// The parts that the chip database serves. There is at least one.
    pub parts: Vec<String>,
    /// The key is any name. Only [`Tile::tile_type`] and the error texts use it.
    pub tile_types: IndexMap<String, TileType>,
    /// One for each `(x, y)` of the grid.
    pub tiles: IndexMap<(i32, i32), Tile>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tile {
    pub name: String,
    /// A key of [`FasmNames::tile_types`].
    pub tile_type: String,
    /// The name of each site of the tile type, in its order.
    pub sites: Vec<String>,
}

/// Tiles of one chip tile type can have different FASM tile types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileType {
    /// The name of a tile type of the chip data.
    pub chip_type: String,
    /// One for each PIP of the chip tile type, from its source wire to its destination wire.
    /// `None` is inside a site and has no FASM name.
    pub pips: IndexMap<(String, String), Option<Pip>>,
    pub sites: Vec<Site>,
    /// All features of the tile type, those of its PIPs included.
    pub features: Vec<Feature>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pip {
    pub kind: PipKind,
    /// The feature that names the PIP. It names no other PIP.
    pub feature: Option<String>,
    /// The other features that switch the PIP on.
    pub needs: Vec<String>,
    /// The index in [`TileType::sites`] of the site that the PIP passes through.
    pub through: Option<u32>,
    /// The PIP also needs features in other tiles.
    pub needs_other_tiles: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub site_type: String,
    /// The start of each feature name of the site.
    pub prefix: Option<String>,
    pub pins: Vec<Pin>,
    pub luts: Vec<Lut>,
    pub settings: Vec<Setting>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lut {
    /// Unique within the site.
    pub name: String,
    /// The feature whose value holds the table.
    pub init: String,
    pub outputs: Vec<LutOutput>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// Unique within the site.
    pub name: String,
    pub value: SettingKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingKind {
    /// Each option with the features that it sets. An option without features is a default.
    Options(Vec<(String, Vec<String>)>),
    /// A number, which is the value of the feature.
    Word(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub name: String,
    /// The name of a wire of the chip tile type.
    pub wire: String,
    pub direction: PinDirection,
    /// The constant that the pin drives.
    pub constant: Option<Constant>,
}
