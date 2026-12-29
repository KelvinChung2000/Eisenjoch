use std::cell::Cell;
use std::mem::offset_of;
use std::ops::Range;

use zerocopy::{FromBytes, Immutable, KnownLayout};

use super::check::check;
use super::model::{
    Bit, FasmSection, Feature, Lut, LutOutput, Pin, Pip, Setting, SettingKind, Site, Tile, TileType,
};
use super::records::{
    BitRecord, FeatureRecord, Header, LutOutputRecord, LutRecord, OptionRecord, PinRecord,
    PipRecord, SettingRecord, SiteRecord, TileRecord, TileTypeRecord, ABSENT, CONSTANTS,
    DIRECTIONS, FLAGS, PIP_KINDS,
};
use super::{FasmSectionError, SECTION_VERSION};
use crate::chipdb::validate::{field, index, Items, Site as Place, Validator};
use crate::chipdb::{ChipDb, ChipDbError, Fault, RelSlice};

pub(crate) struct SectionReader<'a> {
    file: Validator<'a>,
    start: usize,
    header: &'a Header,
    strings: Items<'a, RelSlice<u8>>,
    /// The bytes that lists can still take. No two lists of a section share bytes.
    unread: Cell<usize>,
}

impl<'a> SectionReader<'a> {
    pub(crate) fn open(file: &'a [u8], section: &Range<usize>) -> Result<Self, ChipDbError> {
        let start = section.start;
        let file = Validator::new(&file[..section.end]);
        let at = Place::root("fasm_section", start);
        let (_, version) = file.pointee::<[u8; 4]>(&field!(at, Header, version), 0)?;
        let version = u32::from_ne_bytes(*version);
        if version != SECTION_VERSION {
            return Err(ChipDbError::FasmSection(FasmSectionError::Version {
                found: version,
                supported: SECTION_VERSION,
            }));
        }
        let (_, header) = file.pointee::<Header>(&at, 0)?;
        let strings = file.slice(&field!(at, Header, strings), &header.strings)?;
        Ok(Self {
            file,
            start,
            header,
            strings,
            unread: Cell::new(section.len()),
        })
    }

    pub(crate) fn known_ids(&self) -> Result<Vec<String>, ChipDbError> {
        self.texts(
            &field!(self.root(), Header, known_ids),
            &self.header.known_ids,
        )
    }

    /// `known_ids` is the result of [`SectionReader::known_ids`], which building `chipdb` needed.
    pub(crate) fn read(
        &self,
        known_ids: Vec<String>,
        chipdb: &ChipDb,
    ) -> Result<FasmSection, ChipDbError> {
        let at = self.root();
        let tile_types = self.list(
            &field!(at, Header, tile_types),
            &self.header.tile_types,
            |at, record| self.tile_type(at, record, chipdb),
        )?;
        let section = FasmSection {
            known_ids,
            parts: self.texts(&field!(at, Header, parts), &self.header.parts)?,
            tiles: self.list(
                &field!(at, Header, tiles),
                &self.header.tiles,
                |at, record| self.tile(at, record, tile_types.len()),
            )?,
            tile_types,
        };
        check(&section, chipdb)?;
        Ok(section)
    }

    fn root(&self) -> Place<'static> {
        Place::root("fasm_section", self.start)
    }

    fn tile(
        &self,
        at: &Place<'_>,
        record: &TileRecord,
        tile_types: usize,
    ) -> Result<Tile, ChipDbError> {
        Ok(Tile {
            name: self.text(&field!(at, TileRecord, name), record.name)?,
            tile_type: item(
                &field!(at, TileRecord, tile_type),
                record.tile_type,
                tile_types,
            )?,
            sites: self.texts(&field!(at, TileRecord, sites), &record.sites)?,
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
        let features = self.list(
            &field!(at, TileTypeRecord, features),
            &record.features,
            |at, record| self.feature(at, record),
        )?;
        let sites = self.list(
            &field!(at, TileTypeRecord, sites),
            &record.sites,
            |at, record| self.site(at, record, wires, features.len()),
        )?;
        let pips = self.list(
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
        let needs = self.list(
            &field!(at, PipRecord, needs),
            &record.needs,
            |at, &feature| item(at, feature, features),
        )?;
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
            site_type: self.text(&field!(at, SiteRecord, site_type), record.site_type)?,
            prefix: match record.prefix {
                ABSENT => None,
                prefix => Some(self.text(&prefix_at, prefix)?),
            },
            pins: self.list(&field!(at, SiteRecord, pins), &record.pins, |at, record| {
                self.pin(at, record, wires)
            })?,
            luts: self.list(&field!(at, SiteRecord, luts), &record.luts, |at, record| {
                self.lut(at, record, features)
            })?,
            settings: self.list(
                &field!(at, SiteRecord, settings),
                &record.settings,
                |at, record| self.setting(at, record, features),
            )?,
        })
    }

    fn lut(&self, at: &Place<'_>, record: &LutRecord, features: usize) -> Result<Lut, ChipDbError> {
        Ok(Lut {
            name: self.text(&field!(at, LutRecord, name), record.name)?,
            init: item(&field!(at, LutRecord, init), record.init, features)?,
            outputs: self.list(
                &field!(at, LutRecord, outputs),
                &record.outputs,
                |at, record| {
                    Ok(LutOutput {
                        name: self.text(&field!(at, LutOutputRecord, name), record.name)?,
                        inputs: self.texts(&field!(at, LutOutputRecord, inputs), &record.inputs)?,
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
        let name = self.text(&field!(at, SettingRecord, name), record.name)?;
        let word = optional(&field!(at, SettingRecord, word), record.word, features)?;
        let options = self.list(
            &field!(at, SettingRecord, options),
            &record.options,
            |at, record| {
                let name = self.text(&field!(at, OptionRecord, name), record.name)?;
                let sets = field!(at, OptionRecord, features);
                let sets = self.list(&sets, &record.features, |at, &feature| {
                    item(at, feature, features)
                })?;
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
            name: self.text(&field!(at, PinRecord, name), record.name)?,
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
            name: self.text(&field!(at, FeatureRecord, name), record.name)?,
            width: record.width,
            bits: self.list(&field!(at, FeatureRecord, bits), &record.bits, |at, bit| {
                Ok(Bit {
                    address: bit.address,
                    number: bit.number,
                    value: decode(&field!(at, BitRecord, value), &FLAGS, bit.value)?,
                })
            })?,
        })
    }

    fn list<T: FromBytes + KnownLayout + Immutable, U>(
        &self,
        at: &Place<'_>,
        records: &RelSlice<T>,
        read: impl Fn(&Place<'_>, &T) -> Result<U, ChipDbError>,
    ) -> Result<Vec<U>, ChipDbError> {
        let records = self.file.slice(at, records)?;
        let unread = self.unread.get().checked_sub(size_of_val(records.items));
        self.unread
            .set(unread.ok_or_else(|| at.fault(Fault::SharedList))?);
        records
            .sites(at)
            .map(|(at, record)| read(&at, record))
            .collect()
    }

    fn texts(&self, at: &Place<'_>, ids: &RelSlice<u32>) -> Result<Vec<String>, ChipDbError> {
        self.list(at, ids, |at, &id| self.text(at, id))
    }

    fn text(&self, at: &Place<'_>, id: u32) -> Result<String, ChipDbError> {
        let position = index(at, id.into(), self.strings.len())?;
        let root = self.root();
        let strings_at = field!(root, Header, strings);
        let at = self.strings.site(&strings_at, position);
        let bytes = self.file.slice(&at, &self.strings.items[position])?.items;
        match std::str::from_utf8(bytes) {
            Ok(text) => Ok(text.to_owned()),
            Err(_) => Err(at.fault(Fault::NotUtf8)),
        }
    }
}

fn item(at: &Place<'_>, value: u32, len: usize) -> Result<u32, ChipDbError> {
    index(at, value.into(), len).map(|_| value)
}

fn optional(at: &Place<'_>, value: u32, len: usize) -> Result<Option<u32>, ChipDbError> {
    match value {
        ABSENT => Ok(None),
        value => item(at, value, len).map(Some),
    }
}

fn decode<T: Copy>(at: &Place<'_>, values: &[T], code: u32) -> Result<T, ChipDbError> {
    index(at, code.into(), values.len()).map(|position| values[position])
}
