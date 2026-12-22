use rustc_hash::FxHashSet;

use super::model::{FasmSection, TileType};
use super::FasmSectionError;
use crate::chipdb::ChipDb;

pub(super) fn check(section: &FasmSection, chipdb: &ChipDb) -> Result<(), FasmSectionError> {
    for tile_type in &section.tile_types {
        check_tile_type(tile_type, chipdb)?;
    }
    check_tiles(section, chipdb)
}

fn check_tile_type(tile_type: &TileType, chipdb: &ChipDb) -> Result<(), FasmSectionError> {
    let type_name = || chip_type_name(chipdb, tile_type.chip_type);
    let chip_pips = chipdb
        .tile_type_by_index(tile_type.chip_type as i32)
        .pips
        .len();
    if tile_type.pips.len() != chip_pips {
        return Err(FasmSectionError::PipCount {
            tile_type: type_name(),
            section: tile_type.pips.len(),
            chip: chip_pips,
        });
    }

    let mut names = FxHashSet::default();
    for feature in &tile_type.features {
        if !names.insert(feature.name.as_str()) {
            return Err(FasmSectionError::DuplicateFeature {
                tile_type: type_name(),
                feature: feature.name.clone(),
            });
        }
        if let Some(bit) = feature.bits.iter().find(|bit| bit.address >= feature.width) {
            return Err(FasmSectionError::BitAddress {
                tile_type: type_name(),
                feature: feature.name.clone(),
                address: bit.address,
                width: feature.width,
            });
        }
    }

    let mut naming = FxHashSet::default();
    for feature in tile_type
        .pips
        .iter()
        .flatten()
        .filter_map(|pip| pip.feature)
    {
        if !naming.insert(feature) {
            return Err(FasmSectionError::SharedFeature {
                tile_type: type_name(),
                feature: tile_type.features[feature as usize].name.clone(),
            });
        }
    }
    Ok(())
}

fn check_tiles(section: &FasmSection, chipdb: &ChipDb) -> Result<(), FasmSectionError> {
    let chip_tiles = chipdb.num_tiles() as usize;
    if section.tiles.len() != chip_tiles {
        return Err(FasmSectionError::TileCount {
            section: section.tiles.len(),
            chip: chip_tiles,
        });
    }
    let mut tile_names = FxHashSet::default();
    let mut site_names = FxHashSet::default();
    for (chip_tile, tile) in (0..).zip(&section.tiles) {
        let tile_type = &section.tile_types[tile.tile_type as usize];
        let chip_type = chipdb.tile_type_index(chip_tile) as u32;
        if tile_type.chip_type != chip_type {
            return Err(FasmSectionError::ChipType {
                tile: tile.name.clone(),
                section: chip_type_name(chipdb, tile_type.chip_type),
                chip: chip_type_name(chipdb, chip_type),
            });
        }
        if tile.sites.len() != tile_type.sites.len() {
            return Err(FasmSectionError::SiteCount {
                tile: tile.name.clone(),
                names: tile.sites.len(),
                sites: tile_type.sites.len(),
            });
        }
        if !tile_names.insert(tile.name.as_str()) {
            return Err(FasmSectionError::DuplicateTile {
                name: tile.name.clone(),
            });
        }
        if let Some(name) = tile
            .sites
            .iter()
            .find(|name| !site_names.insert(name.as_str()))
        {
            return Err(FasmSectionError::DuplicateSite { name: name.clone() });
        }
    }
    Ok(())
}

fn chip_type_name(chipdb: &ChipDb, chip_type: u32) -> String {
    let type_name = chipdb.tile_type_by_index(chip_type as i32).type_name;
    match chipdb.constid_str(type_name) {
        Some(name) => name.to_owned(),
        None => format!("#{chip_type}"),
    }
}
