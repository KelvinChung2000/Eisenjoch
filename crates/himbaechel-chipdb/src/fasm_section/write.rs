use std::mem::offset_of;

use super::model::{
    FasmSection, Feature, Lut, LutOutput, Pip, Setting, SettingKind, Site, Tile, TileType,
};
use super::records::{
    BitRecord, FeatureRecord, Header, LutOutputRecord, LutRecord, OptionRecord, PinRecord,
    PipRecord, SettingRecord, SiteRecord, TileRecord, TileTypeRecord, CONSTANTS, DIRECTIONS, FLAGS,
    PIP_KINDS,
};
use super::SECTION_VERSION;
use crate::chipdb::relwriter::RelWriter;
use crate::chipdb::RelSlice;
use crate::sections::{code, optional_index, Prologue, SectionError, Written, ABSENT};

pub(super) fn encode(section: &FasmSection) -> Result<Vec<u8>, SectionError> {
    let mut out = RelWriter::new(Vec::new());
    let header = out.push(&[Header {
        prologue: Prologue::new(SECTION_VERSION),
        known_ids: RelSlice::EMPTY,
        parts: RelSlice::EMPTY,
        tiles: RelSlice::EMPTY,
        tile_types: RelSlice::EMPTY,
    }]);
    out.texts(header + offset_of!(Header, known_ids), &section.known_ids)?;
    out.texts(header + offset_of!(Header, parts), &section.parts)?;
    out.tiles(header + offset_of!(Header, tiles), &section.tiles)?;
    out.tile_types(header + offset_of!(Header, tile_types), &section.tile_types)?;
    out.finish(header)
}

impl<'a> RelWriter<'a> {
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
                    through: optional_index(pip.and_then(|pip| pip.through))?,
                    feature: optional_index(pip.and_then(|pip| pip.feature))?,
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
                    word: optional_index(match setting.value {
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
