use indexmap::IndexMap;
use rustc_hash::FxHashSet;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{
    site_settings, with_fasm_names, Bit, Constant, FasmNames, FasmNamesFileError, Feature, Lut,
    LutOutput, Pin, PinDirection, Pip, PipKind, Site, Tile, TileType,
};
use crate::chipdb::{BelDataPod, ChipDb, TileTypePod};
use crate::netlist::PortType;

const FILE_VERSION: u32 = 1;
const TIE_OFF: &str = "TIEOFF";

#[derive(Deserialize)]
struct FileVersion {
    version: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NamesFile {
    #[serde(rename = "version")]
    _version: u32,
    chipdb_sha256: String,
    known_ids: Vec<String>,
    parts: Vec<String>,
    tile_name: String,
    site_name: String,
    pip_feature: String,
    tile_types: IndexMap<String, FileTileType>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileTileType {
    features: IndexMap<String, String>,
    luts: IndexMap<String, Vec<FileLut>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileLut {
    name: String,
    init: String,
    outputs: Vec<FileLutOutput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileLutOutput {
    name: String,
    inputs: Vec<String>,
    first_bit: u32,
}

/// The bytes of `chipdb`, a chip database without names, with the FASM names of `file`.
///
/// `file` is a JSON text that a generator writes beside its chip database. It holds what the chip
/// data does not: features with their bits, LUTs, and rules for the names of tiles, sites and PIPs.
pub fn with_fasm_names_file(chipdb: &[u8], file: &str) -> Result<Vec<u8>, FasmNamesFileError> {
    let FileVersion { version } = serde_json::from_str(file)?;
    if version != FILE_VERSION {
        return Err(FasmNamesFileError::Version {
            found: version,
            supported: FILE_VERSION,
        });
    }
    let file: NamesFile = serde_json::from_str(file)?;
    let found = format!("{:x}", Sha256::digest(chipdb));
    if found != file.chipdb_sha256 {
        return Err(FasmNamesFileError::OtherChipDb {
            expected: file.chipdb_sha256,
            found,
        });
    }
    let chip = ChipDb::from_bytes_with_known_constids(chipdb, &file.known_ids)?;
    Ok(with_fasm_names(chipdb, &names(file, &chip)?)?)
}

fn names(file: NamesFile, chipdb: &ChipDb) -> Result<FasmNames, FasmNamesFileError> {
    let tile_name = Rule::new("tile_name", &file.tile_name, ["x", "y"])?;
    let site_name = Rule::new("site_name", &file.site_name, ["tile", "site"])?;
    let pip_feature = Rule::new("pip_feature", &file.pip_feature, ["source", "destination"])?;

    let chip_types: IndexMap<&str, &TileTypePod> = (0..chipdb.num_tile_types())
        .map(|index| {
            let chip_type = chipdb.tile_type_by_index(index as i32);
            Ok((text(chipdb, chip_type.type_name)?, chip_type))
        })
        .collect::<Result<_, FasmNamesFileError>>()?;
    let tile_types = file
        .tile_types
        .iter()
        .map(|(name, tile_type)| {
            let reader = TileTypeReader {
                name,
                file: tile_type,
                chip_type: chip_types.get(name.as_str()).copied(),
                chipdb,
            };
            Ok((name.clone(), reader.tile_type(&pip_feature)?))
        })
        .collect::<Result<IndexMap<_, _>, FasmNamesFileError>>()?;

    let tiles = (0..chipdb.num_tiles())
        .map(|index| {
            let (x, y) = chipdb.tile_xy(index);
            let tile_type = text(chipdb, chipdb.tile_type(index).type_name)?;
            let Some(names) = tile_types.get(tile_type) else {
                return Err(FasmNamesFileError::MissingTileType {
                    tile_type: tile_type.to_owned(),
                });
            };
            let name = tile_name.fill([&x.to_string(), &y.to_string()]);
            let sites = names
                .sites
                .iter()
                .map(|site| site_name.fill([&name, site.prefix.as_deref().unwrap_or(TIE_OFF)]))
                .collect();
            let tile = Tile {
                name,
                tile_type: tile_type.to_owned(),
                sites,
            };
            Ok(((x, y), tile))
        })
        .collect::<Result<_, _>>()?;
    Ok(FasmNames {
        known_ids: file.known_ids,
        parts: file.parts,
        tile_types,
        tiles,
    })
}

struct TileTypeReader<'a> {
    name: &'a str,
    file: &'a FileTileType,
    /// `None` is a name that the chip data does not have, which [`with_fasm_names`] rejects.
    chip_type: Option<&'a TileTypePod>,
    chipdb: &'a ChipDb,
}

impl<'a> TileTypeReader<'a> {
    fn tile_type(&self, pip_feature: &Rule<2>) -> Result<TileType, FasmNamesFileError> {
        let features = self.features()?;
        let (pips, sites) = match self.chip_type {
            Some(chip_type) => (
                self.pips(chip_type, &features, pip_feature)?,
                self.sites(chip_type, &features)?,
            ),
            None => (IndexMap::new(), vec![]),
        };
        Ok(TileType {
            chip_type: self.name.to_owned(),
            pips,
            sites,
            features: features.into_values().collect(),
        })
    }

    fn features(&self) -> Result<IndexMap<&'a str, Feature>, FasmNamesFileError> {
        let mut features: IndexMap<&str, Feature> = IndexMap::new();
        for (entry, bits) in &self.file.features {
            let (name, address) = self.address(entry)?;
            let feature = features.entry(name).or_insert_with(|| Feature {
                name: name.to_owned(),
                width: 1,
                bits: vec![],
            });
            for bit in bits.split_ascii_whitespace() {
                let number = bit.strip_prefix('!').unwrap_or(bit).parse().map_err(|_| {
                    FasmNamesFileError::Bit {
                        tile_type: self.name.to_owned(),
                        feature: entry.clone(),
                        bit: bit.to_owned(),
                    }
                })?;
                feature.width = feature.width.max(address + 1);
                feature.bits.push(Bit {
                    address,
                    number,
                    value: !bit.starts_with('!'),
                });
            }
        }
        Ok(features)
    }

    fn address(&self, entry: &'a str) -> Result<(&'a str, u32), FasmNamesFileError> {
        let Some((name, address)) = entry.split_once('[') else {
            return Ok((entry, 0));
        };
        address
            .strip_suffix(']')
            .and_then(|address| address.parse().ok())
            .map(|address| (name, address))
            .ok_or_else(|| FasmNamesFileError::Address {
                tile_type: self.name.to_owned(),
                feature: entry.to_owned(),
            })
    }

    fn wire(&self, chip_type: &TileTypePod, wire: i32) -> Result<&'a str, FasmNamesFileError> {
        text(self.chipdb, chip_type.wires.get()[wire as usize].name)
    }

    fn pips(
        &self,
        chip_type: &TileTypePod,
        features: &IndexMap<&str, Feature>,
        rule: &Rule<2>,
    ) -> Result<IndexMap<(String, String), Option<Pip>>, FasmNamesFileError> {
        (chip_type.pips.get().iter())
            .map(|pip| {
                let source = self.wire(chip_type, pip.src_wire)?;
                let destination = self.wire(chip_type, pip.dst_wire)?;
                let name = rule.fill([source, destination]);
                let Some(feature) = features.get(name.as_str()) else {
                    return Err(FasmNamesFileError::MissingPipFeature {
                        tile_type: self.name.to_owned(),
                        source_wire: source.to_owned(),
                        destination_wire: destination.to_owned(),
                        feature: name,
                    });
                };
                let pip = Pip {
                    kind: if feature.bits.is_empty() {
                        PipKind::Always
                    } else {
                        PipKind::Programmable
                    },
                    feature: Some(name),
                    needs: vec![],
                    through: None,
                    needs_other_tiles: false,
                };
                Ok(((source.to_owned(), destination.to_owned()), Some(pip)))
            })
            .collect()
    }

    /// One site for each BEL, and one that drives the constant wires that no BEL drives.
    fn sites(
        &self,
        chip_type: &TileTypePod,
        features: &IndexMap<&str, Feature>,
    ) -> Result<Vec<Site>, FasmNamesFileError> {
        let bels = chip_type.bels.get();
        let known: FxHashSet<&str> = (bels.iter())
            .map(|bel| text(self.chipdb, bel.name))
            .collect::<Result<_, _>>()?;
        if let Some(bel) = (self.file.luts.keys()).find(|bel| !known.contains(bel.as_str())) {
            return Err(FasmNamesFileError::UnknownBel {
                tile_type: self.name.to_owned(),
                bel: bel.clone(),
            });
        }
        let constants = self.constants(chip_type)?;
        let mut undriven = constants.clone();
        let features: Vec<Feature> = features.values().cloned().collect();
        let mut sites = Vec::with_capacity(bels.len() + 1);
        for bel in bels {
            let name = text(self.chipdb, bel.name)?;
            sites.push(Site {
                site_type: text(self.chipdb, bel.bel_type)?.to_owned(),
                prefix: Some(name.to_owned()),
                pins: self.pins(chip_type, bel, &constants, &mut undriven)?,
                luts: (self.file.luts.get(name).into_iter().flatten())
                    .map(FileLut::lut)
                    .collect(),
                settings: site_settings(name, &features),
            });
        }
        if !undriven.is_empty() {
            sites.push(Site {
                site_type: TIE_OFF.to_owned(),
                prefix: None,
                pins: undriven
                    .iter()
                    .map(|(&wire, &constant)| {
                        let wire = self.wire(chip_type, wire)?;
                        Ok(Pin {
                            name: wire.to_owned(),
                            wire: wire.to_owned(),
                            direction: PinDirection::Output,
                            constant: Some(constant),
                        })
                    })
                    .collect::<Result<_, FasmNamesFileError>>()?,
                luts: vec![],
                settings: vec![],
            });
        }
        Ok(sites)
    }

    fn constants(
        &self,
        chip_type: &TileTypePod,
    ) -> Result<IndexMap<i32, Constant>, FasmNamesFileError> {
        let mut constants = IndexMap::new();
        for (index, wire) in chip_type.wires.get().iter().enumerate() {
            let constant = match text(self.chipdb, wire.const_value)? {
                "" => continue,
                "0" => Constant::Gnd,
                "1" => Constant::Vcc,
                constant => {
                    return Err(FasmNamesFileError::UnknownConstant {
                        tile_type: self.name.to_owned(),
                        wire: text(self.chipdb, wire.name)?.to_owned(),
                        constant: constant.to_owned(),
                    })
                }
            };
            constants.insert(index as i32, constant);
        }
        Ok(constants)
    }

    fn pins(
        &self,
        chip_type: &TileTypePod,
        bel: &BelDataPod,
        constants: &IndexMap<i32, Constant>,
        undriven: &mut IndexMap<i32, Constant>,
    ) -> Result<Vec<Pin>, FasmNamesFileError> {
        (bel.pins.get().iter())
            .map(|pin| {
                let name = text(self.chipdb, pin.name)?;
                let (direction, constant) = if pin.dir == PortType::In as i32 {
                    (PinDirection::Input, None)
                } else if pin.dir == PortType::Out as i32 {
                    undriven.shift_remove(&{ pin.wire });
                    (PinDirection::Output, constants.get(&{ pin.wire }).copied())
                } else {
                    return Err(FasmNamesFileError::InOutPin {
                        tile_type: self.name.to_owned(),
                        bel: text(self.chipdb, bel.name)?.to_owned(),
                        pin: name.to_owned(),
                    });
                };
                Ok(Pin {
                    name: name.to_owned(),
                    wire: self.wire(chip_type, pin.wire)?.to_owned(),
                    direction,
                    constant,
                })
            })
            .collect()
    }
}

impl FileLut {
    fn lut(&self) -> Lut {
        Lut {
            name: self.name.clone(),
            init: self.init.clone(),
            outputs: (self.outputs.iter())
                .map(|output| LutOutput {
                    name: output.name.clone(),
                    inputs: output.inputs.clone(),
                    first_bit: output.first_bit,
                })
                .collect(),
        }
    }
}

fn text(chipdb: &ChipDb, constid: i32) -> Result<&str, FasmNamesFileError> {
    chipdb
        .constid_str(constid)
        .ok_or(FasmNamesFileError::UnknownConstid { constid })
}

/// A name with `{placeholders}`.
struct Rule<'a, const N: usize> {
    template: &'a str,
    placeholders: [String; N],
}

impl<'a, const N: usize> Rule<'a, N> {
    fn new(
        rule: &'static str,
        template: &'a str,
        placeholders: [&str; N],
    ) -> Result<Self, FasmNamesFileError> {
        let placeholders = placeholders.map(|name| format!("{{{name}}}"));
        let rest =
            (placeholders.iter()).fold(template.to_owned(), |rest, name| rest.replace(name, ""));
        if rest.contains(['{', '}']) {
            return Err(FasmNamesFileError::Rule {
                rule,
                template: template.to_owned(),
                placeholders: placeholders.join(" and "),
            });
        }
        Ok(Self {
            template,
            placeholders,
        })
    }

    fn fill(&self, values: [&str; N]) -> String {
        (self.placeholders.iter().zip(values))
            .fold(self.template.to_owned(), |name, (placeholder, value)| {
                name.replace(placeholder, value)
            })
    }
}
