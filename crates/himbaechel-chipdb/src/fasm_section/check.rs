use crate::chipdb::RawRecords;
use rustc_hash::{FxBuildHasher, FxHashSet};

use super::records::{
    FeatureRecord, LutOutputRecord, PipRecord, SiteRecord, TileRecord, TileTypeRecord, PIP_KINDS,
};
use super::{FasmSectionError, SiteFault};
use crate::chipdb::{ChipDb, PipDataPod};
use crate::sections::{SectionBody, ABSENT};

pub(super) fn check_records(
    body: &SectionBody<'_>,
    parts_len: usize,
    tiles: &[TileRecord],
    tile_types: &[TileTypeRecord],
    chipdb: &ChipDb,
) -> Result<(), FasmSectionError> {
    if parts_len == 0 {
        return Err(FasmSectionError::NoParts);
    }
    check_wire_names(chipdb)?;
    for tile_type in tile_types {
        check_tile_type_record(body, tile_type, chipdb)?;
    }
    check_tile_records(body, tiles, tile_types, chipdb)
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

fn check_tile_type_record(
    body: &SectionBody<'_>,
    tile_type: &TileTypeRecord,
    chipdb: &ChipDb,
) -> Result<(), FasmSectionError> {
    let type_name = || chip_type_name(chipdb, tile_type.chip_type);
    let chip_pips = chipdb
        .tile_type_by_index(tile_type.chip_type as i32)
        .pips
        .get();
    let pips = tile_type.pips.get();
    if pips.len() != chip_pips.len() {
        return Err(FasmSectionError::PipCount {
            tile_type: type_name(),
            section: pips.len(),
            chip: chip_pips.len(),
        });
    }
    let sites = tile_type.sites.get();
    check_ends_records(tile_type.chip_type, pips, sites, chip_pips, chipdb)?;

    let features = tile_type.features.get();
    let mut names = FxHashSet::default();
    for feature in features {
        let name = body.validated_str(feature.name);
        if !names.insert(name) {
            return Err(FasmSectionError::DuplicateFeature {
                tile_type: type_name(),
                feature: name.to_owned(),
            });
        }
        if let Some(bit) = feature
            .bits
            .get()
            .iter()
            .find(|bit| bit.address >= feature.width)
        {
            return Err(FasmSectionError::BitAddress {
                tile_type: type_name(),
                feature: name.to_owned(),
                address: bit.address,
                width: feature.width,
            });
        }
    }

    let mut naming = FxHashSet::default();
    for pip in pips {
        if PIP_KINDS[usize::from(pip.kind)].is_some() && pip.feature != ABSENT {
            let feature = pip.feature;
            if !naming.insert(feature) {
                return Err(FasmSectionError::SharedFeature {
                    tile_type: type_name(),
                    feature: body
                        .validated_str(features[feature as usize].name)
                        .to_owned(),
                });
            }
        }
    }
    for site in sites {
        check_luts_record(body, site, features)
            .and_then(|()| check_settings_record(body, site))
            .map_err(|fault| FasmSectionError::Site {
                tile_type: type_name(),
                site_type: body.validated_str(site.site_type).to_owned(),
                fault: Box::new(fault),
            })?;
    }
    Ok(())
}

fn check_luts_record(
    body: &SectionBody<'_>,
    site: &SiteRecord,
    features: &[FeatureRecord],
) -> Result<(), SiteFault> {
    let luts = site.luts.get();
    if let Some(lut) = repeated_str(luts.iter().map(|lut| body.validated_str(lut.name))) {
        return Err(SiteFault::DuplicateLut { lut });
    }
    let pins: FxHashSet<&str> = site
        .pins
        .get()
        .iter()
        .map(|pin| body.validated_str(pin.name))
        .collect();
    for lut in luts {
        let lut_name = || body.validated_str(lut.name).to_owned();
        let outputs = lut.outputs.get();
        if let Some(output) =
            repeated_str(outputs.iter().map(|output| body.validated_str(output.name)))
        {
            return Err(SiteFault::DuplicateOutput {
                lut: lut_name(),
                output,
            });
        }
        for output in outputs {
            let inputs = output.inputs.get();
            if let Some(input) = repeated_str(inputs.iter().map(|&id| body.validated_str(id))) {
                return Err(SiteFault::DuplicateInput {
                    lut: lut_name(),
                    output: body.validated_str(output.name).to_owned(),
                    input,
                });
            }
            if let Some(input) = inputs
                .iter()
                .map(|&id| body.validated_str(id))
                .find(|input| !pins.contains(input))
            {
                return Err(SiteFault::InputWithoutPin {
                    lut: lut_name(),
                    output: body.validated_str(output.name).to_owned(),
                    input: input.to_owned(),
                });
            }
            let init = &features[lut.init as usize];
            if !table_fits_record(output, init.width) {
                return Err(SiteFault::TableTooLarge {
                    lut: lut_name(),
                    output: body.validated_str(output.name).to_owned(),
                    inputs: inputs.len(),
                    first_bit: output.first_bit,
                    feature: body.validated_str(init.name).to_owned(),
                    width: init.width,
                });
            }
        }
    }
    Ok(())
}

fn table_fits_record(output: &LutOutputRecord, width: u32) -> bool {
    u32::try_from(output.inputs.len())
        .ok()
        .and_then(|inputs| 1u64.checked_shl(inputs))
        .is_some_and(|entries| u64::from(output.first_bit) + entries <= width.into())
}

fn check_settings_record(body: &SectionBody<'_>, site: &SiteRecord) -> Result<(), SiteFault> {
    let settings = site.settings.get();
    if let Some(setting) = repeated_str(
        settings
            .iter()
            .map(|setting| body.validated_str(setting.name)),
    ) {
        return Err(SiteFault::DuplicateSetting { setting });
    }
    for setting in settings {
        if setting.word == ABSENT {
            let options = setting.options.get();
            if let Some(option) =
                repeated_str(options.iter().map(|opt| body.validated_str(opt.name)))
            {
                return Err(SiteFault::DuplicateOption {
                    setting: body.validated_str(setting.name).to_owned(),
                    option,
                });
            }
        }
    }
    Ok(())
}

fn repeated_str<'n>(names: impl IntoIterator<Item = &'n str>) -> Option<String> {
    let mut seen = FxHashSet::default();
    names
        .into_iter()
        .find(|&name| !seen.insert(name))
        .map(str::to_owned)
}

fn check_ends_records(
    chip_type: u32,
    pips: &[PipRecord],
    sites: &[SiteRecord],
    chip_pips: &[PipDataPod],
    chipdb: &ChipDb,
) -> Result<(), FasmSectionError> {
    let type_name = || chip_type_name(chipdb, chip_type);
    let wires = chipdb.tile_type_by_index(chip_type as i32).wires.get();
    let wire_name = |wire: i32| {
        let name = chipdb.constid_str(wires[wire as usize].name);
        name.expect("check_wire_names ran first").to_owned()
    };
    let mut ends = FxHashSet::default();
    for (pip, chip_pip) in pips.iter().zip(chip_pips) {
        if PIP_KINDS[usize::from(pip.kind)].is_none() {
            continue;
        }
        let (from, to) = (chip_pip.src_wire, chip_pip.dst_wire);
        if !ends.insert((from, to)) {
            return Err(FasmSectionError::ParallelPips {
                tile_type: type_name(),
                from: wire_name(from),
                to: wire_name(to),
            });
        }
        if pip.through != ABSENT {
            let pins = sites[pip.through as usize].pins.get();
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

fn check_tile_records(
    body: &SectionBody<'_>,
    tiles: &[TileRecord],
    tile_types: &[TileTypeRecord],
    chipdb: &ChipDb,
) -> Result<(), FasmSectionError> {
    let chip_tiles = chipdb.num_tiles() as usize;
    if tiles.len() != chip_tiles {
        return Err(FasmSectionError::TileCount {
            section: tiles.len(),
            chip: chip_tiles,
        });
    }
    let mut tile_names = FxHashSet::with_capacity_and_hasher(tiles.len(), FxBuildHasher);
    let mut site_names = FxHashSet::default();
    for (chip_tile, tile) in (0..).zip(tiles) {
        let tile_type = &tile_types[tile.tile_type as usize];
        let chip_type = chipdb.tile_type_index(chip_tile) as u32;
        let tile_name = body.validated_str(tile.name);
        if tile_type.chip_type != chip_type {
            return Err(FasmSectionError::ChipType {
                tile: tile_name.to_owned(),
                section: chip_type_name(chipdb, tile_type.chip_type),
                chip: chip_type_name(chipdb, chip_type),
            });
        }
        let tile_sites = tile.sites.get();
        if tile_sites.len() != tile_type.sites.len() {
            return Err(FasmSectionError::SiteCount {
                tile: tile_name.to_owned(),
                names: tile_sites.len(),
                sites: tile_type.sites.len(),
            });
        }
        if !tile_names.insert(tile_name) {
            return Err(FasmSectionError::DuplicateTile {
                name: tile_name.to_owned(),
            });
        }
        if let Some(name) = tile_sites
            .iter()
            .map(|&id| body.validated_str(id))
            .find(|&name| !site_names.insert(name))
        {
            return Err(FasmSectionError::DuplicateSite {
                name: name.to_owned(),
            });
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
