use std::mem::offset_of;

use indexmap::IndexSet;

use super::model::{FasmSection, Feature, Lut, Pip, Setting, SettingKind, Site, Tile, TileType};
use super::records::{
    BitRecord, FeatureRecord, Header, LutOutputRecord, LutRecord, OptionRecord, PinRecord,
    PipRecord, SettingRecord, SiteRecord, TileRecord, TileTypeRecord, ABSENT, CONSTANTS,
    DIRECTIONS, FLAGS, PIP_KINDS,
};
use super::{FasmSectionError, SECTION_ALIGN, SECTION_VERSION, TRAILER_MAGIC};
use crate::chipdb::relwriter::{positions, RelWriter};
use crate::chipdb::RelSlice;

type Written = Result<(), FasmSectionError>;

pub(super) fn encode(chip_data: &[u8], section: &FasmSection) -> Result<Vec<u8>, FasmSectionError> {
    let mut out = RelWriter::new(chip_data.to_vec());
    out.align(SECTION_ALIGN);
    let header = out.push(&[Header {
        version: SECTION_VERSION,
        strings: RelSlice::EMPTY,
        known_ids: RelSlice::EMPTY,
        parts: RelSlice::EMPTY,
        tiles: RelSlice::EMPTY,
        tile_types: RelSlice::EMPTY,
    }]);
    let mut encoder = Encoder {
        out,
        strings: IndexSet::new(),
    };
    encoder.texts(header + offset_of!(Header, known_ids), &section.known_ids)?;
    encoder.texts(header + offset_of!(Header, parts), &section.parts)?;
    encoder.tiles(header + offset_of!(Header, tiles), &section.tiles)?;
    encoder.tile_types(header + offset_of!(Header, tile_types), &section.tile_types)?;
    encoder.string_table(header + offset_of!(Header, strings))?;

    let mut bytes = encoder.out.into_bytes();
    let length = (bytes.len() - header) as u64;
    bytes.extend_from_slice(&length.to_le_bytes());
    bytes.extend_from_slice(TRAILER_MAGIC);
    Ok(bytes)
}

struct Encoder<'a> {
    out: RelWriter,
    strings: IndexSet<&'a str>,
}

impl<'a> Encoder<'a> {
    fn text(&mut self, text: &'a str) -> u32 {
        self.strings.insert_full(text).0 as u32
    }

    fn texts(&mut self, field: usize, texts: &'a [String]) -> Written {
        let ids: Vec<u32> = texts.iter().map(|text| self.text(text)).collect();
        self.out.link(field, &ids)?;
        Ok(())
    }

    fn string_table(&mut self, field: usize) -> Written {
        let records = vec![RelSlice::<u8>::EMPTY; self.strings.len()];
        let start = self.out.link(field, &records)?;
        for (at, text) in positions::<RelSlice<u8>>(start).zip(&self.strings) {
            self.out.link(at, text.as_bytes())?;
        }
        Ok(())
    }

    fn tiles(&mut self, field: usize, tiles: &'a [Tile]) -> Written {
        let records: Vec<_> = tiles
            .iter()
            .map(|tile| TileRecord {
                name: self.text(&tile.name),
                tile_type: tile.tile_type,
                sites: RelSlice::EMPTY,
            })
            .collect();
        let start = self.out.link(field, &records)?;
        for (at, tile) in positions::<TileRecord>(start).zip(tiles) {
            self.texts(at + offset_of!(TileRecord, sites), &tile.sites)?;
        }
        Ok(())
    }

    fn tile_types(&mut self, field: usize, tile_types: &'a [TileType]) -> Written {
        let records: Vec<_> = tile_types
            .iter()
            .map(|tile_type| TileTypeRecord {
                chip_type: tile_type.chip_type,
                pips: RelSlice::EMPTY,
                sites: RelSlice::EMPTY,
                features: RelSlice::EMPTY,
            })
            .collect();
        let start = self.out.link(field, &records)?;
        for (at, tile_type) in positions::<TileTypeRecord>(start).zip(tile_types) {
            self.pips(at + offset_of!(TileTypeRecord, pips), &tile_type.pips)?;
            self.sites(at + offset_of!(TileTypeRecord, sites), &tile_type.sites)?;
            self.features(
                at + offset_of!(TileTypeRecord, features),
                &tile_type.features,
            )?;
        }
        Ok(())
    }

    fn pips(&mut self, field: usize, pips: &[Option<Pip>]) -> Written {
        let records = pips
            .iter()
            .map(|pip| {
                Ok(PipRecord {
                    kind: code(&PIP_KINDS, pip.as_ref().map(|pip| pip.kind)),
                    elsewhere: code(&FLAGS, pip.as_ref().is_some_and(|pip| pip.elsewhere)),
                    through: optional(pip.as_ref().and_then(|pip| pip.through))?,
                    feature: optional(pip.as_ref().and_then(|pip| pip.feature))?,
                    needs: RelSlice::EMPTY,
                })
            })
            .collect::<Result<Vec<_>, FasmSectionError>>()?;
        let start = self.out.link(field, &records)?;
        for (at, pip) in positions::<PipRecord>(start).zip(pips) {
            if let Some(pip) = pip {
                self.out
                    .link(at + offset_of!(PipRecord, needs), &pip.needs)?;
            }
        }
        Ok(())
    }

    fn sites(&mut self, field: usize, sites: &'a [Site]) -> Written {
        let records: Vec<_> = sites
            .iter()
            .map(|site| SiteRecord {
                site_type: self.text(&site.site_type),
                prefix: match &site.prefix {
                    Some(prefix) => self.text(prefix),
                    None => ABSENT,
                },
                pins: RelSlice::EMPTY,
                luts: RelSlice::EMPTY,
                settings: RelSlice::EMPTY,
            })
            .collect();
        let start = self.out.link(field, &records)?;
        for (at, site) in positions::<SiteRecord>(start).zip(sites) {
            let pins: Vec<_> = site
                .pins
                .iter()
                .map(|pin| PinRecord {
                    name: self.text(&pin.name),
                    wire: pin.wire,
                    direction: code(&DIRECTIONS, pin.direction),
                    constant: code(&CONSTANTS, pin.constant),
                })
                .collect();
            self.out.link(at + offset_of!(SiteRecord, pins), &pins)?;
            self.luts(at + offset_of!(SiteRecord, luts), &site.luts)?;
            self.settings(at + offset_of!(SiteRecord, settings), &site.settings)?;
        }
        Ok(())
    }

    fn luts(&mut self, field: usize, luts: &'a [Lut]) -> Written {
        let records: Vec<_> = luts
            .iter()
            .map(|lut| LutRecord {
                name: self.text(&lut.name),
                init: lut.init,
                outputs: RelSlice::EMPTY,
            })
            .collect();
        let start = self.out.link(field, &records)?;
        for (at, lut) in positions::<LutRecord>(start).zip(luts) {
            let outputs: Vec<_> = lut
                .outputs
                .iter()
                .map(|output| LutOutputRecord {
                    name: self.text(&output.name),
                    first_bit: output.first_bit,
                    inputs: RelSlice::EMPTY,
                })
                .collect();
            let start = self
                .out
                .link(at + offset_of!(LutRecord, outputs), &outputs)?;
            for (at, output) in positions::<LutOutputRecord>(start).zip(&lut.outputs) {
                self.texts(at + offset_of!(LutOutputRecord, inputs), &output.inputs)?;
            }
        }
        Ok(())
    }

    fn settings(&mut self, field: usize, settings: &'a [Setting]) -> Written {
        let records = settings
            .iter()
            .map(|setting| {
                Ok(SettingRecord {
                    name: self.text(&setting.name),
                    word: optional(match setting.value {
                        SettingKind::Options(_) => None,
                        SettingKind::Word(feature) => Some(feature),
                    })?,
                    options: RelSlice::EMPTY,
                })
            })
            .collect::<Result<Vec<_>, FasmSectionError>>()?;
        let start = self.out.link(field, &records)?;
        for (at, setting) in positions::<SettingRecord>(start).zip(settings) {
            if let SettingKind::Options(options) = &setting.value {
                self.options(at + offset_of!(SettingRecord, options), options)?;
            }
        }
        Ok(())
    }

    fn options(&mut self, field: usize, options: &'a [(String, Vec<u32>)]) -> Written {
        let records: Vec<_> = options
            .iter()
            .map(|(name, _)| OptionRecord {
                name: self.text(name),
                features: RelSlice::EMPTY,
            })
            .collect();
        let start = self.out.link(field, &records)?;
        for (at, (_, features)) in positions::<OptionRecord>(start).zip(options) {
            self.out
                .link(at + offset_of!(OptionRecord, features), features)?;
        }
        Ok(())
    }

    fn features(&mut self, field: usize, features: &'a [Feature]) -> Written {
        let records: Vec<_> = features
            .iter()
            .map(|feature| FeatureRecord {
                name: self.text(&feature.name),
                width: feature.width,
                bits: RelSlice::EMPTY,
            })
            .collect();
        let start = self.out.link(field, &records)?;
        for (at, feature) in positions::<FeatureRecord>(start).zip(features) {
            let bits: Vec<_> = feature
                .bits
                .iter()
                .map(|bit| BitRecord {
                    address: bit.address,
                    number: bit.number,
                    value: bit.value.into(),
                })
                .collect();
            self.out.link(at + offset_of!(FeatureRecord, bits), &bits)?;
        }
        Ok(())
    }
}

fn optional(index: Option<u32>) -> Result<u32, FasmSectionError> {
    match index {
        Some(ABSENT) => Err(FasmSectionError::ReservedIndex),
        Some(index) => Ok(index),
        None => Ok(ABSENT),
    }
}

fn code<T: PartialEq>(values: &[T], value: T) -> u16 {
    values
        .iter()
        .position(|candidate| *candidate == value)
        .expect("the code table holds every value") as u16
}
