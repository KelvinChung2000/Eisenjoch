use std::mem::{offset_of, take};

use super::model::{
    FasmSection, Feature, Lut, LutOutput, Pip, Setting, SettingKind, Site, Tile, TileType,
};
use super::records::{
    BitRecord, FeatureRecord, Header, LutOutputRecord, LutRecord, OptionRecord, PinRecord,
    PipRecord, SettingRecord, SiteRecord, TileRecord, TileTypeRecord, ABSENT, CONSTANTS,
    DIRECTIONS, FLAGS, PIP_KINDS,
};
use super::{FasmSectionError, SECTION_ALIGN, SECTION_VERSION, TRAILER_MAGIC};
use crate::chipdb::relwriter::RelWriter;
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
    out.texts(header + offset_of!(Header, known_ids), &section.known_ids)?;
    out.texts(header + offset_of!(Header, parts), &section.parts)?;
    out.tiles(header + offset_of!(Header, tiles), &section.tiles)?;
    out.tile_types(header + offset_of!(Header, tile_types), &section.tile_types)?;
    out.string_table(header + offset_of!(Header, strings))?;

    let mut bytes = out.into_bytes();
    let length = (bytes.len() - header) as u64;
    bytes.extend_from_slice(&length.to_le_bytes());
    bytes.extend_from_slice(TRAILER_MAGIC);
    Ok(bytes)
}

impl<'a> RelWriter<'a> {
    fn text(&mut self, text: &'a str) -> u32 {
        self.strings.insert_full(text).0 as u32
    }

    fn texts(&mut self, field: usize, texts: &'a [String]) -> Written {
        let ids: Vec<u32> = texts.iter().map(|text| self.text(text)).collect();
        self.link(field, &ids)?;
        Ok(())
    }

    fn string_table(&mut self, field: usize) -> Written {
        let strings = take(&mut self.strings);
        self.link_records(
            field,
            strings.iter(),
            |_, _| Ok(RelSlice::<u8>::EMPTY),
            |out, at, text| {
                out.link(at, text.as_bytes())?;
                Ok(())
            },
        )
    }

    fn tiles(&mut self, field: usize, tiles: &'a [Tile]) -> Written {
        self.link_records(
            field,
            tiles.iter(),
            |out, tile| {
                Ok(TileRecord {
                    name: out.text(&tile.name),
                    tile_type: tile.tile_type,
                    sites: RelSlice::EMPTY,
                })
            },
            |out, at, tile| out.texts(at + offset_of!(TileRecord, sites), &tile.sites),
        )
    }

    fn tile_types(&mut self, field: usize, tile_types: &'a [TileType]) -> Written {
        self.link_records(
            field,
            tile_types.iter(),
            |_, tile_type| {
                Ok(TileTypeRecord {
                    chip_type: tile_type.chip_type,
                    pips: RelSlice::EMPTY,
                    sites: RelSlice::EMPTY,
                    features: RelSlice::EMPTY,
                })
            },
            |out, at, tile_type| {
                out.pips(at + offset_of!(TileTypeRecord, pips), &tile_type.pips)?;
                out.sites(at + offset_of!(TileTypeRecord, sites), &tile_type.sites)?;
                let features = at + offset_of!(TileTypeRecord, features);
                out.features(features, &tile_type.features)
            },
        )
    }

    fn pips(&mut self, field: usize, pips: &[Option<Pip>]) -> Written {
        self.link_records(
            field,
            pips.iter().map(Option::as_ref),
            |_, pip| {
                Ok(PipRecord {
                    kind: code(&PIP_KINDS, pip.map(|pip| pip.kind)),
                    elsewhere: code(&FLAGS, pip.is_some_and(|pip| pip.elsewhere)),
                    through: optional(pip.and_then(|pip| pip.through))?,
                    feature: optional(pip.and_then(|pip| pip.feature))?,
                    needs: RelSlice::EMPTY,
                })
            },
            |out, at, pip| {
                if let Some(pip) = pip {
                    out.link(at + offset_of!(PipRecord, needs), &pip.needs)?;
                }
                Ok(())
            },
        )
    }

    fn sites(&mut self, field: usize, sites: &'a [Site]) -> Written {
        self.link_records(
            field,
            sites.iter(),
            |out, site| {
                Ok(SiteRecord {
                    site_type: out.text(&site.site_type),
                    prefix: site.prefix.as_ref().map_or(ABSENT, |text| out.text(text)),
                    pins: RelSlice::EMPTY,
                    luts: RelSlice::EMPTY,
                    settings: RelSlice::EMPTY,
                })
            },
            |out, at, site| {
                let pins = site.pins.iter().map(|pin| PinRecord {
                    name: out.text(&pin.name),
                    wire: pin.wire,
                    direction: code(&DIRECTIONS, pin.direction),
                    constant: code(&CONSTANTS, pin.constant),
                });
                let pins: Vec<_> = pins.collect();
                out.link(at + offset_of!(SiteRecord, pins), &pins)?;
                out.luts(at + offset_of!(SiteRecord, luts), &site.luts)?;
                out.settings(at + offset_of!(SiteRecord, settings), &site.settings)
            },
        )
    }

    fn luts(&mut self, field: usize, luts: &'a [Lut]) -> Written {
        self.link_records(
            field,
            luts.iter(),
            |out, lut| {
                Ok(LutRecord {
                    name: out.text(&lut.name),
                    init: lut.init,
                    outputs: RelSlice::EMPTY,
                })
            },
            |out, at, lut| out.lut_outputs(at + offset_of!(LutRecord, outputs), &lut.outputs),
        )
    }

    fn lut_outputs(&mut self, field: usize, outputs: &'a [LutOutput]) -> Written {
        self.link_records(
            field,
            outputs.iter(),
            |out, output| {
                Ok(LutOutputRecord {
                    name: out.text(&output.name),
                    first_bit: output.first_bit,
                    inputs: RelSlice::EMPTY,
                })
            },
            |out, at, output| out.texts(at + offset_of!(LutOutputRecord, inputs), &output.inputs),
        )
    }

    fn settings(&mut self, field: usize, settings: &'a [Setting]) -> Written {
        self.link_records(
            field,
            settings.iter(),
            |out, setting| {
                Ok(SettingRecord {
                    name: out.text(&setting.name),
                    word: optional(match setting.value {
                        SettingKind::Options(_) => None,
                        SettingKind::Word(feature) => Some(feature),
                    })?,
                    options: RelSlice::EMPTY,
                })
            },
            |out, at, setting| match &setting.value {
                SettingKind::Options(options) => {
                    out.options(at + offset_of!(SettingRecord, options), options)
                }
                SettingKind::Word(_) => Ok(()),
            },
        )
    }

    fn options(&mut self, field: usize, options: &'a [(String, Vec<u32>)]) -> Written {
        self.link_records(
            field,
            options.iter(),
            |out, (name, _)| {
                Ok(OptionRecord {
                    name: out.text(name),
                    features: RelSlice::EMPTY,
                })
            },
            |out, at, (_, features)| {
                out.link(at + offset_of!(OptionRecord, features), features)?;
                Ok(())
            },
        )
    }

    fn features(&mut self, field: usize, features: &'a [Feature]) -> Written {
        self.link_records(
            field,
            features.iter(),
            |out, feature| {
                Ok(FeatureRecord {
                    name: out.text(&feature.name),
                    width: feature.width,
                    bits: RelSlice::EMPTY,
                })
            },
            |out, at, feature| {
                let bits = feature.bits.iter().map(|bit| BitRecord {
                    address: bit.address,
                    number: bit.number,
                    value: bit.value.into(),
                });
                out.link(
                    at + offset_of!(FeatureRecord, bits),
                    &bits.collect::<Vec<_>>(),
                )?;
                Ok(())
            },
        )
    }
}

fn optional(index: Option<u32>) -> Result<u32, FasmSectionError> {
    match index {
        Some(ABSENT) => Err(FasmSectionError::ReservedIndex),
        Some(index) => Ok(index),
        None => Ok(ABSENT),
    }
}

fn code<T: PartialEq + Copy>(values: &[T], value: T) -> u16 {
    values
        .iter()
        .position(|candidate| *candidate == value)
        .expect("the code table holds every value") as u16
}
