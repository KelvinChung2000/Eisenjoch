use crate::chipdb::RelRangeError;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FasmSectionError {
    #[error("the length of the FASM section does not fit the file. Regenerate the chip database.")]
    Trailer,
    #[error(
        "the FASM section has version {found}, and this release reads version {supported}. \
         Regenerate the chip database with a matching writer."
    )]
    Version { found: u32, supported: u32 },
    #[error(
        "the FASM section has {section} tiles, and the chip data has {chip}. \
         Regenerate the chip database."
    )]
    TileCount { section: usize, chip: usize },
    #[error(
        "the FASM section gives tile {tile} the chip tile type {section}, and the chip data gives \
         it {chip}. Regenerate the chip database."
    )]
    ChipType {
        tile: String,
        section: String,
        chip: String,
    },
    #[error(
        "the FASM section has {section} PIPs for tile type {tile_type}, and the chip data has \
         {chip}. Regenerate the chip database."
    )]
    PipCount {
        tile_type: String,
        section: usize,
        chip: usize,
    },
    #[error(
        "tile {tile} names {names} sites, and its tile type has {sites}. \
         Correct the chip database generator."
    )]
    SiteCount {
        tile: String,
        names: usize,
        sites: usize,
    },
    #[error("two tiles have the name {name}. Correct the chip database generator.")]
    DuplicateTile { name: String },
    #[error("two sites have the name {name}. Correct the chip database generator.")]
    DuplicateSite { name: String },
    #[error(
        "tile type {tile_type} has feature {feature} twice. Correct the chip database generator."
    )]
    DuplicateFeature { tile_type: String, feature: String },
    #[error(
        "feature {feature} names two PIPs of tile type {tile_type}. \
         Correct the chip database generator."
    )]
    SharedFeature { tile_type: String, feature: String },
    #[error(
        "feature {feature} of tile type {tile_type} has a bit at address {address}, and its width \
         is {width}. Correct the chip database generator."
    )]
    BitAddress {
        tile_type: String,
        feature: String,
        address: u32,
        width: u32,
    },
    #[error(
        "index {} marks an absent index in the file. Use a lower index.",
        u32::MAX
    )]
    ReservedIndex,
    #[error(transparent)]
    TooLarge(#[from] RelRangeError),
}
