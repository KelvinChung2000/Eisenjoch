use crate::chipdb::ChipDbError;

/// `tile_type` is a key of [`FasmNames::tile_types`](super::FasmNames::tile_types).
#[derive(Debug, thiserror::Error)]
pub enum FasmNamesError {
    #[error(
        "tile type {tile_type} has the chip tile type {chip_type}, which the chip data does not \
         have. Use the name of a tile type of the chip data."
    )]
    UnknownChipType {
        tile_type: String,
        chip_type: String,
    },
    #[error(
        "tile type {tile_type} has no entry for the PIP from {source_wire} to {destination_wire}. \
         Add the PIP, and give it no name if it is inside a site."
    )]
    MissingPip {
        tile_type: String,
        source_wire: String,
        destination_wire: String,
    },
    #[error(
        "tile type {tile_type} has an entry for a PIP from {source_wire} to {destination_wire}, \
         which the chip data does not have. Remove the entry or correct its wires."
    )]
    UnknownPip {
        tile_type: String,
        source_wire: String,
        destination_wire: String,
    },
    #[error(
        "the PIP from {source_wire} to {destination_wire} of tile type {tile_type} uses feature \
         {feature}, which the tile type does not have. Add it to the features of the tile type."
    )]
    UnknownFeature {
        tile_type: String,
        source_wire: String,
        destination_wire: String,
        feature: String,
    },
    #[error(
        "the PIP from {source_wire} to {destination_wire} of tile type {tile_type} passes through \
         site {site}, and the number of sites is {sites}. Use a lower index."
    )]
    UnknownSite {
        tile_type: String,
        source_wire: String,
        destination_wire: String,
        site: u32,
        sites: usize,
    },
    #[error(
        "pin {pin} of a {site_type} site of tile type {tile_type} is on wire {wire}, which the \
         chip data does not have. Use the name of a wire of the tile type."
    )]
    UnknownWire {
        tile_type: String,
        site_type: String,
        pin: String,
        wire: String,
    },
    #[error(
        "LUT {lut} of a {site_type} site of tile type {tile_type} uses feature {feature}, which \
         the tile type does not have. Add it to the features of the tile type."
    )]
    UnknownLutFeature {
        tile_type: String,
        site_type: String,
        lut: String,
        feature: String,
    },
    #[error(
        "setting {setting} of a {site_type} site of tile type {tile_type} uses feature {feature}, \
         which the tile type does not have. Add it to the features of the tile type."
    )]
    UnknownSettingFeature {
        tile_type: String,
        site_type: String,
        setting: String,
        feature: String,
    },
    #[error("the tile at X{x}Y{y} has no FASM names. Add an entry for each tile of the grid.")]
    MissingTile { x: i32, y: i32 },
    #[error(
        "tile {tile} is at X{x}Y{y}, outside the grid of {width} by {height} tiles. \
         Remove the entry or correct its place."
    )]
    UnknownTile {
        tile: String,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
    },
    #[error(
        "tile {tile} has tile type {tile_type}, which the FASM names do not have. \
         Add the tile type or correct the key."
    )]
    UnknownTileType { tile: String, tile_type: String },
    #[error(transparent)]
    ChipDb(#[from] ChipDbError),
}

/// A file of FASM names that [`with_fasm_names_file`](super::with_fasm_names_file) cannot use.
#[derive(Debug, thiserror::Error)]
pub enum FasmNamesFileError {
    #[error("the FASM names are not a names file: {0}. Write the file again with its generator.")]
    Json(#[from] serde_json::Error),
    #[error(
        "the names file has version {found}, and this eisenjoch reads version {supported}. \
         Use an eisenjoch and a generator that agree."
    )]
    Version { found: u32, supported: u32 },
    #[error(
        "the names file belongs to a chip database with the SHA-256 {expected}, and this one has \
         {found}. Use the two files of one export, and a chip database without names."
    )]
    OtherChipDb { expected: String, found: String },
    #[error(
        "the rule {rule} is {template:?}, which has a brace outside a placeholder that it knows. \
         Use only {placeholders}."
    )]
    Rule {
        rule: &'static str,
        template: String,
        placeholders: String,
    },
    #[error(
        "feature {feature} of tile type {tile_type} has the bit {bit:?}. Give each bit as a \
         number, with `!` before it if the feature clears it."
    )]
    Bit {
        tile_type: String,
        feature: String,
        bit: String,
    },
    #[error(
        "feature {feature} of tile type {tile_type} has no number in its brackets. \
         Write a bit of a vector as `NAME[3]`."
    )]
    Address { tile_type: String, feature: String },
    #[error(
        "the names file has no tile type {tile_type}, which the chip database has. \
         Add an entry for each tile type."
    )]
    MissingTileType { tile_type: String },
    #[error(
        "tile type {tile_type} has no feature {feature} for its PIP from {source_wire} to \
         {destination_wire}. Add the feature, without bits if the PIP is permanent."
    )]
    MissingPipFeature {
        tile_type: String,
        source_wire: String,
        destination_wire: String,
        feature: String,
    },
    #[error(
        "tile type {tile_type} has LUTs for BEL {bel}, which the chip database does not have. \
         Use the name of a BEL of the tile type."
    )]
    UnknownBel { tile_type: String, bel: String },
    #[error(
        "pin {pin} of BEL {bel} of tile type {tile_type} is an inout, and FASM names have only \
         inputs and outputs. Leave the pin out of the chip database."
    )]
    InOutPin {
        tile_type: String,
        bel: String,
        pin: String,
    },
    #[error("wire {wire} of tile type {tile_type} has the constant {constant:?}. Use `0` or `1`.")]
    UnknownConstant {
        tile_type: String,
        wire: String,
        constant: String,
    },
    #[error(
        "the chip database uses the constid {constid}, which has no text. Generate the chip \
         database and its names file again."
    )]
    UnknownConstid { constid: i32 },
    #[error(transparent)]
    Names(#[from] FasmNamesError),
}

impl From<ChipDbError> for FasmNamesFileError {
    fn from(error: ChipDbError) -> Self {
        Self::Names(error.into())
    }
}
