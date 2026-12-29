use derive_more::Display;
use serde::Deserialize;

/// `known_ids` holds the constids from index 1 on, as
/// [`ChipDb::load_with_known_constids`](crate::chipdb::ChipDb::load_with_known_constids) takes them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FasmSection {
    pub known_ids: Vec<String>,
    pub parts: Vec<String>,
    /// One for each tile of the chip data, in its order.
    pub tiles: Vec<Tile>,
    pub tile_types: Vec<TileType>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tile {
    pub name: String,
    pub tile_type: u32,
    /// The name of each site of the tile type, in its order.
    pub sites: Vec<String>,
}

/// Tiles of one chip tile type can have different FASM tile types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TileType {
    pub chip_type: u32,
    /// One for each PIP of the chip tile type. `None` is inside a site and has no FASM name.
    pub pips: Vec<Option<Pip>>,
    pub sites: Vec<Site>,
    pub features: Vec<Feature>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pip {
    pub kind: PipKind,
    /// The PIP also needs features in other tiles.
    pub elsewhere: bool,
    /// The site that the PIP passes through.
    pub through: Option<u32>,
    /// The feature that names the PIP. It names no other PIP.
    pub feature: Option<u32>,
    /// The other features that switch the PIP on.
    pub needs: Vec<u32>,
}

/// How a PIP is configured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PipKind {
    /// Configuration bits select it.
    Programmable,
    /// A permanent connection, without bits.
    Always,
    /// Connected when nothing else drives the destination, without bits.
    Default,
    /// A router hint that two outputs carry the same value, without bits.
    Hint,
    /// The device has the PIP, but the database has no feature for it.
    Undocumented,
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lut {
    /// Unique within the site.
    pub name: String,
    /// The feature whose value holds the table.
    pub init: u32,
    pub outputs: Vec<LutOutput>,
}

/// Input `i` is bit `i` of the table index. Entry `n` of the table is bit `first_bit + n` of
/// the value of [`Lut::init`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LutOutput {
    /// Unique within the LUT.
    pub name: String,
    /// Pin names of the site.
    pub inputs: Vec<String>,
    pub first_bit: u32,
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
    Options(Vec<(String, Vec<u32>)>),
    /// A number, which is the value of the feature.
    Word(u32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pin {
    pub name: String,
    pub wire: u32,
    pub direction: PinDirection,
    /// The constant that the pin drives.
    pub constant: Option<Constant>,
}

/// Whether a site pin drives its wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PinDirection {
    Input,
    Output,
}

/// The value of a tie-off. It prints as `1'b0` or `1'b1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Display)]
pub enum Constant {
    #[display("1'b0")]
    Gnd,
    #[display("1'b1")]
    Vcc,
}

impl Constant {
    /// `gnd` or `vcc`, for the name of a net.
    pub fn keyword(self) -> &'static str {
        match self {
            Self::Gnd => "gnd",
            Self::Vcc => "vcc",
        }
    }
}

/// `name` is relative to the tile. An empty bit list is a feature that sets nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Feature {
    pub name: String,
    pub width: u32,
    pub bits: Vec<Bit>,
}

/// A configuration bit of a feature. Two features of a tile that need different values for one bit
/// exclude each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bit {
    /// The place in the value of the feature.
    pub address: u32,
    /// Any number that is unique within the tile type. It is not a place in the bitstream.
    pub number: u32,
    pub value: bool,
}
