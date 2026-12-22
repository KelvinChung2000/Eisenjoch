use rustc_hash::FxHashSet;

use super::model::{FasmSection, TileType};
use super::FasmSectionError;
use crate::chipdb::{ChipDb, PipDataPod};

pub(super) fn check(section: &FasmSection, chipdb: &ChipDb) -> Result<(), FasmSectionError> {
    if section.parts.is_empty() {
        return Err(FasmSectionError::NoParts);
    }
    check_wire_names(chipdb)?;
    for tile_type in &section.tile_types {
        check_tile_type(tile_type, chipdb)?;
    }
    check_tiles(section, chipdb)
}

/// FASM names refer to wires by name, so each wire of a tile type needs its own.
pub(crate) fn check_wire_names(chipdb: &ChipDb) -> Result<(), FasmSectionError> {
    (0..chipdb.num_tile_types() as u32)
        .try_for_each(|chip_type| check_wire_names_of(chip_type, chipdb))
}

fn check_wire_names_of(chip_type: u32, chipdb: &ChipDb) -> Result<(), FasmSectionError> {
    let type_name = || chip_type_name(chipdb, chip_type);
    let mut names = FxHashSet::default();
    let wires = chipdb.tile_type_by_index(chip_type as i32).wires.get();
    for (index, wire) in wires.iter().enumerate() {
        let Some(name) = chipdb.constid_str(wire.name) else {
            return Err(FasmSectionError::UnnamedWire {
                tile_type: type_name(),
                index,
            });
        };
        if !names.insert(name) {
            return Err(FasmSectionError::DuplicateWire {
                tile_type: type_name(),
                wire: name.to_owned(),
            });
        }
    }
    Ok(())
}

fn check_tile_type(tile_type: &TileType, chipdb: &ChipDb) -> Result<(), FasmSectionError> {
    let type_name = || chip_type_name(chipdb, tile_type.chip_type);
    let chip_pips = chipdb
        .tile_type_by_index(tile_type.chip_type as i32)
        .pips
        .get();
    if tile_type.pips.len() != chip_pips.len() {
        return Err(FasmSectionError::PipCount {
            tile_type: type_name(),
            section: tile_type.pips.len(),
            chip: chip_pips.len(),
        });
    }
    check_ends(tile_type, chip_pips, chipdb)?;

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

fn check_ends(
    tile_type: &TileType,
    chip_pips: &[PipDataPod],
    chipdb: &ChipDb,
) -> Result<(), FasmSectionError> {
    let type_name = || chip_type_name(chipdb, tile_type.chip_type);
    let wires = chipdb
        .tile_type_by_index(tile_type.chip_type as i32)
        .wires
        .get();
    let wire_name = |wire: i32| {
        let name = chipdb.constid_str(wires[wire as usize].name);
        name.expect("check_wire_names ran first").to_owned()
    };
    let mut ends = FxHashSet::default();
    for (pip, chip_pip) in tile_type.pips.iter().zip(chip_pips) {
        let Some(pip) = pip else { continue };
        let (from, to) = (chip_pip.src_wire, chip_pip.dst_wire);
        if !ends.insert((from, to)) {
            return Err(FasmSectionError::ParallelPips {
                tile_type: type_name(),
                from: wire_name(from),
                to: wire_name(to),
            });
        }
        if let Some(site) = pip.through {
            let pins = &tile_type.sites[site as usize].pins;
            if let Some(wire) = [from, to]
                .into_iter()
                .find(|&wire| pins.iter().all(|pin| pin.wire != wire as u32))
            {
                return Err(FasmSectionError::ThroughWithoutPin {
                    tile_type: type_name(),
                    from: wire_name(from),
                    to: wire_name(to),
                    wire: wire_name(wire),
                });
            }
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
