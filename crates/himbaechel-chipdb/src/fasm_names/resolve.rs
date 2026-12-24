use rustc_hash::{FxHashMap, FxHashSet};

use super::model::{FasmNames, Lut, Pip, Setting, SettingKind, Site, Tile, TileType};
use super::FasmNamesError;
use crate::chipdb::{ChipDb, ChipDbError};
use crate::fasm_section::{self as section, check_wire_names, FasmSection};

pub(super) fn resolve(names: &FasmNames, chipdb: &ChipDb) -> Result<FasmSection, FasmNamesError> {
    check_wire_names(chipdb).map_err(ChipDbError::from)?;
    let chip_types: FxHashMap<&str, u32> = (0..chipdb.num_tile_types() as u32)
        .filter_map(|index| {
            let chip_type = chipdb.tile_type_by_index(index as i32);
            Some((chipdb.constid_str(chip_type.type_name)?, index))
        })
        .collect();
    let tile_types = names
        .tile_types
        .iter()
        .map(|(key, tile_type)| {
            let Some(&chip_type) = chip_types.get(tile_type.chip_type.as_str()) else {
                return Err(FasmNamesError::UnknownChipType {
                    tile_type: key.clone(),
                    chip_type: tile_type.chip_type.clone(),
                });
            };
            TileTypeResolver::new(key, tile_type, chip_type, chipdb).tile_type()
        })
        .collect::<Result<_, _>>()?;
    Ok(FasmSection {
        known_ids: names.known_ids.clone(),
        parts: names.parts.clone(),
        tiles: tiles(names, chipdb)?,
        tile_types,
    })
}

struct TileTypeResolver<'a> {
    key: &'a str,
    names: &'a TileType,
    chip_type: u32,
    wires: FxHashMap<&'a str, u32>,
    /// The wires of each PIP of the chip data, in its order.
    pips: Vec<(&'a str, &'a str)>,
    features: FxHashMap<&'a str, u32>,
}

impl<'a> TileTypeResolver<'a> {
    fn new(key: &'a str, names: &'a TileType, chip_type: u32, chipdb: &'a ChipDb) -> Self {
        let chip = chipdb.tile_type_by_index(chip_type as i32);
        let wires: Vec<&str> = chip
            .wires
            .get()
            .iter()
            .map(|wire| {
                chipdb
                    .constid_str(wire.name)
                    .expect("check_wire_names ran first")
            })
            .collect();
        Self {
            key,
            names,
            chip_type,
            pips: chip
                .pips
                .get()
                .iter()
                .map(|pip| (wires[pip.src_wire as usize], wires[pip.dst_wire as usize]))
                .collect(),
            wires: wires.into_iter().zip(0..).collect(),
            features: names
                .features
                .iter()
                .map(|feature| feature.name.as_str())
                .zip(0..)
                .collect(),
        }
    }

    fn tile_type(&self) -> Result<section::TileType, FasmNamesError> {
        Ok(section::TileType {
            chip_type: self.chip_type,
            pips: self.pips()?,
            sites: self
                .names
                .sites
                .iter()
                .map(|site| self.site(site))
                .collect::<Result<_, _>>()?,
            features: self.names.features.clone(),
        })
    }

    fn pips(&self) -> Result<Vec<Option<section::Pip>>, FasmNamesError> {
        let chip_pips: FxHashSet<_> = self.pips.iter().copied().collect();
        let mut named = FxHashMap::default();
        for ((source, destination), pip) in &self.names.pips {
            let ends = (source.as_str(), destination.as_str());
            if !chip_pips.contains(&ends) {
                return Err(FasmNamesError::UnknownPip {
                    tile_type: self.key.to_owned(),
                    source_wire: source.clone(),
                    destination_wire: destination.clone(),
                });
            }
            named.insert(ends, pip);
        }
        self.pips
            .iter()
            .map(|&ends| match named.get(&ends) {
                Some(Some(pip)) => self.pip(ends, pip).map(Some),
                Some(None) => Ok(None),
                None => Err(FasmNamesError::MissingPip {
                    tile_type: self.key.to_owned(),
                    source_wire: ends.0.to_owned(),
                    destination_wire: ends.1.to_owned(),
                }),
            })
            .collect()
    }

    fn feature(
        &self,
        name: &str,
        unknown: impl FnOnce(String) -> FasmNamesError,
    ) -> Result<u32, FasmNamesError> {
        let index = self.features.get(name).copied();
        index.ok_or_else(|| unknown(name.to_owned()))
    }

    fn pip(
        &self,
        (source, destination): (&str, &str),
        pip: &Pip,
    ) -> Result<section::Pip, FasmNamesError> {
        let feature = |name: &String| {
            self.feature(name, |feature| FasmNamesError::UnknownFeature {
                tile_type: self.key.to_owned(),
                source_wire: source.to_owned(),
                destination_wire: destination.to_owned(),
                feature,
            })
        };
        let sites = self.names.sites.len();
        if let Some(site) = pip.through.filter(|&site| site as usize >= sites) {
            return Err(FasmNamesError::UnknownSite {
                tile_type: self.key.to_owned(),
                source_wire: source.to_owned(),
                destination_wire: destination.to_owned(),
                site,
                sites,
            });
        }
        Ok(section::Pip {
            kind: pip.kind,
            elsewhere: pip.needs_other_tiles,
            through: pip.through,
            feature: pip.feature.as_ref().map(feature).transpose()?,
            needs: pip.needs.iter().map(feature).collect::<Result<_, _>>()?,
        })
    }

    fn site(&self, site: &Site) -> Result<section::Site, FasmNamesError> {
        let pins = site.pins.iter().map(|pin| {
            let Some(&wire) = self.wires.get(pin.wire.as_str()) else {
                return Err(FasmNamesError::UnknownWire {
                    tile_type: self.key.to_owned(),
                    site_type: site.site_type.clone(),
                    pin: pin.name.clone(),
                    wire: pin.wire.clone(),
                });
            };
            Ok(section::Pin {
                name: pin.name.clone(),
                wire,
                direction: pin.direction,
                constant: pin.constant,
            })
        });
        Ok(section::Site {
            site_type: site.site_type.clone(),
            prefix: site.prefix.clone(),
            pins: pins.collect::<Result<_, _>>()?,
            luts: site
                .luts
                .iter()
                .map(|lut| self.lut(&site.site_type, lut))
                .collect::<Result<_, _>>()?,
            settings: site
                .settings
                .iter()
                .map(|setting| self.setting(&site.site_type, setting))
                .collect::<Result<_, _>>()?,
        })
    }

    fn lut(&self, site_type: &str, lut: &Lut) -> Result<section::Lut, FasmNamesError> {
        let init = self.feature(&lut.init, |feature| FasmNamesError::UnknownLutFeature {
            tile_type: self.key.to_owned(),
            site_type: site_type.to_owned(),
            lut: lut.name.clone(),
            feature,
        })?;
        Ok(section::Lut {
            name: lut.name.clone(),
            init,
            outputs: lut.outputs.clone(),
        })
    }

    fn setting(
        &self,
        site_type: &str,
        setting: &Setting,
    ) -> Result<section::Setting, FasmNamesError> {
        let feature = |name: &String| {
            self.feature(name, |feature| FasmNamesError::UnknownSettingFeature {
                tile_type: self.key.to_owned(),
                site_type: site_type.to_owned(),
                setting: setting.name.clone(),
                feature,
            })
        };
        let value = match &setting.value {
            SettingKind::Word(name) => section::SettingKind::Word(feature(name)?),
            SettingKind::Options(options) => section::SettingKind::Options(
                options
                    .iter()
                    .map(|(name, features)| {
                        let features = features.iter().map(feature).collect::<Result<_, _>>()?;
                        Ok((name.clone(), features))
                    })
                    .collect::<Result<_, FasmNamesError>>()?,
            ),
        };
        Ok(section::Setting {
            name: setting.name.clone(),
            value,
        })
    }
}

fn tiles(names: &FasmNames, chipdb: &ChipDb) -> Result<Vec<section::Tile>, FasmNamesError> {
    let (width, height) = (chipdb.width(), chipdb.height());
    let in_grid = |&(x, y): &(i32, i32)| (0..width).contains(&x) && (0..height).contains(&y);
    if let Some((&(x, y), tile)) = names.tiles.iter().find(|(place, _)| !in_grid(place)) {
        return Err(FasmNamesError::UnknownTile {
            tile: tile.name.clone(),
            x,
            y,
            width,
            height,
        });
    }
    (0..chipdb.num_tiles())
        .map(|index| {
            let (x, y) = chipdb.tile_xy(index);
            let Some(tile) = names.tiles.get(&(x, y)) else {
                return Err(FasmNamesError::MissingTile { x, y });
            };
            let Tile {
                name,
                tile_type,
                sites,
            } = tile;
            let Some(tile_type) = names.tile_types.get_index_of(tile_type) else {
                return Err(FasmNamesError::UnknownTileType {
                    tile: name.clone(),
                    tile_type: tile_type.clone(),
                });
            };
            Ok(section::Tile {
                name: name.clone(),
                tile_type: tile_type as u32,
                sites: sites.clone(),
            })
        })
        .collect()
}
