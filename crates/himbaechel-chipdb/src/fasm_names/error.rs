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
