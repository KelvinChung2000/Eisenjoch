use std::mem::offset_of;
use std::ops::Range;

use super::check::check;
use super::model::{
    Bit, FasmSection, Feature, Lut, LutOutput, Pin, Pip, Setting, SettingKind, Site, Tile, TileType,
};
use super::records::{
    BitRecord, FeatureRecord, Header, LutOutputRecord, LutRecord, OptionRecord, PinRecord,
    PipRecord, SettingRecord, SiteRecord, TileRecord, TileTypeRecord, CONSTANTS, DIRECTIONS, FLAGS,
    PIP_KINDS,
};
use super::SECTION_VERSION;
use crate::chipdb::validate::{field, Site as Place};
use crate::chipdb::{ChipDb, ChipDbError, Fault};
use crate::sections::{decode, item, optional, SectionBody, SectionKind, ABSENT};

pub(crate) struct SectionReader<'a> {
    body: SectionBody<'a>,
    header: &'a Header,
}

impl<'a> SectionReader<'a> {
    pub(crate) fn open(file: &'a [u8], at: &Range<usize>) -> Result<Self, ChipDbError> {
        let version = (SectionKind::Fasm, SECTION_VERSION);
        let body = SectionBody::open(file, at, "fasm_section", version)?;
        let header = body.header()?;
        Ok(Self { body, header })
    }

    pub(crate) fn known_ids(&self) -> Result<Vec<String>, ChipDbError> {
        self.body.texts(
            &field!(self.body.root(), Header, known_ids),
            &self.header.known_ids,
        )
    }

    /// `known_ids` is the result of [`SectionReader::known_ids`], which building `chipdb` needed.
    pub(crate) fn read(
        &self,
        known_ids: Vec<String>,
        chipdb: &ChipDb,
    ) -> Result<FasmSection, ChipDbError> {
        let at = self.body.root();
        let tile_types = self.body.list(
            &field!(at, Header, tile_types),
            &self.header.tile_types,
            |at, record| self.tile_type(at, record, chipdb),
        )?;
        let section = FasmSection {
            known_ids,
            parts: self
                .body
                .texts(&field!(at, Header, parts), &self.header.parts)?,
            tiles: self.body.list(
                &field!(at, Header, tiles),
                &self.header.tiles,
                |at, record| self.tile(at, record, tile_types.len()),
            )?,
            tile_types,
        };
        check(&section, chipdb)?;
        Ok(section)
    }

    fn tile(
        &self,
        at: &Place<'_>,
        record: &TileRecord,
        tile_types: usize,
    ) -> Result<Tile, ChipDbError> {
        Ok(Tile {
            name: self.body.text(&field!(at, TileRecord, name), record.name)?,
            tile_type: item(
                &field!(at, TileRecord, tile_type),
                record.tile_type,
                tile_types,
            )?,
            sites: self
                .body
                .texts(&field!(at, TileRecord, sites), &record.sites)?,
        })
    }

    fn tile_type(
        &self,
        at: &Place<'_>,
        record: &TileTypeRecord,
        chipdb: &ChipDb,
    ) -> Result<TileType, ChipDbError> {
        let chip_type = item(
            &field!(at, TileTypeRecord, chip_type),
            record.chip_type,
            chipdb.num_tile_types(),
        )?;
        let wires = chipdb.tile_type_by_index(chip_type as i32).wires.len();
        let features = self.body.list(
            &field!(at, TileTypeRecord, features),
            &record.features,
            |at, record| self.feature(at, record),
        )?;
        let sites = self.body.list(
            &field!(at, TileTypeRecord, sites),
            &record.sites,
            |at, record| self.site(at, record, wires, features.len()),
        )?;
        let pips = self.body.list(
            &field!(at, TileTypeRecord, pips),
            &record.pips,
            |at, record| self.pip(at, record, sites.len(), features.len()),
        )?;
        Ok(TileType {
            chip_type,
            pips,
            sites,
            features,
        })
    }

    fn pip(
        &self,
        at: &Place<'_>,
        record: &PipRecord,
        sites: usize,
        features: usize,
    ) -> Result<Option<Pip>, ChipDbError> {
        let kind = decode(&field!(at, PipRecord, kind), &PIP_KINDS, record.kind.into())?;
        let elsewhere = decode(
            &field!(at, PipRecord, elsewhere),
            &FLAGS,
            record.elsewhere.into(),
        )?;
        let through = optional(&field!(at, PipRecord, through), record.through, sites)?;
        let feature = optional(&field!(at, PipRecord, feature), record.feature, features)?;
        let needs = self
            .body
            .items(&field!(at, PipRecord, needs), &record.needs, features)?;
        let Some(kind) = kind else {
            let bare = !elsewhere && through.is_none() && feature.is_none() && needs.is_empty();
            return if bare {
                Ok(None)
            } else {
                Err(at.fault(Fault::NamedInternalPip))
            };
        };
        Ok(Some(Pip {
            kind,
            elsewhere,
            through,
            feature,
            needs,
        }))
    }

    fn site(
        &self,
        at: &Place<'_>,
        record: &SiteRecord,
        wires: usize,
        features: usize,
    ) -> Result<Site, ChipDbError> {
        let prefix_at = field!(at, SiteRecord, prefix);
        Ok(Site {
            site_type: self
                .body
                .text(&field!(at, SiteRecord, site_type), record.site_type)?,
            prefix: match record.prefix {
                ABSENT => None,
                prefix => Some(self.body.text(&prefix_at, prefix)?),
            },
            pins: self
                .body
                .list(&field!(at, SiteRecord, pins), &record.pins, |at, record| {
                    self.pin(at, record, wires)
                })?,
            luts: self
                .body
                .list(&field!(at, SiteRecord, luts), &record.luts, |at, record| {
                    self.lut(at, record, features)
                })?,
            settings: self.body.list(
                &field!(at, SiteRecord, settings),
                &record.settings,
                |at, record| self.setting(at, record, features),
            )?,
        })
    }

    fn lut(&self, at: &Place<'_>, record: &LutRecord, features: usize) -> Result<Lut, ChipDbError> {
        Ok(Lut {
            name: self.body.text(&field!(at, LutRecord, name), record.name)?,
            init: item(&field!(at, LutRecord, init), record.init, features)?,
            outputs: self.body.list(
                &field!(at, LutRecord, outputs),
                &record.outputs,
                |at, record| {
                    Ok(LutOutput {
                        name: self
                            .body
                            .text(&field!(at, LutOutputRecord, name), record.name)?,
                        inputs: self
                            .body
                            .texts(&field!(at, LutOutputRecord, inputs), &record.inputs)?,
                        first_bit: record.first_bit,
                    })
                },
            )?,
        })
    }

    fn setting(
        &self,
        at: &Place<'_>,
        record: &SettingRecord,
        features: usize,
    ) -> Result<Setting, ChipDbError> {
        let name = self
            .body
            .text(&field!(at, SettingRecord, name), record.name)?;
        let word = optional(&field!(at, SettingRecord, word), record.word, features)?;
        let options = self.body.list(
            &field!(at, SettingRecord, options),
            &record.options,
            |at, record| {
                let name = self
                    .body
                    .text(&field!(at, OptionRecord, name), record.name)?;
                let sets = field!(at, OptionRecord, features);
                let sets = self.body.items(&sets, &record.features, features)?;
                Ok((name, sets))
            },
        )?;
        let value = match word {
            None => SettingKind::Options(options),
            Some(word) if options.is_empty() => SettingKind::Word(word),
            Some(_) => return Err(at.fault(Fault::WordWithOptions)),
        };
        Ok(Setting { name, value })
    }

    fn pin(&self, at: &Place<'_>, record: &PinRecord, wires: usize) -> Result<Pin, ChipDbError> {
        Ok(Pin {
            name: self.body.text(&field!(at, PinRecord, name), record.name)?,
            wire: item(&field!(at, PinRecord, wire), record.wire, wires)?,
            direction: decode(
                &field!(at, PinRecord, direction),
                &DIRECTIONS,
                record.direction.into(),
            )?,
            constant: decode(
                &field!(at, PinRecord, constant),
                &CONSTANTS,
                record.constant.into(),
            )?,
        })
    }

    fn feature(&self, at: &Place<'_>, record: &FeatureRecord) -> Result<Feature, ChipDbError> {
        Ok(Feature {
            name: self
                .body
                .text(&field!(at, FeatureRecord, name), record.name)?,
            width: record.width,
            bits: self
                .body
                .list(&field!(at, FeatureRecord, bits), &record.bits, |at, bit| {
                    Ok(Bit {
                        address: bit.address,
                        number: bit.number,
                        value: decode(&field!(at, BitRecord, value), &FLAGS, bit.value)?,
                    })
                })?,
        })
    }
}
