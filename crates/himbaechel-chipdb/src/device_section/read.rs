use std::mem::offset_of;
use std::ops::Range;

use super::check::check;
use super::model::{DeviceSection, LutType, Site, TileType, Variant};
use super::records::{Header, LutRecord, SiteRecord, SlotRecord, TileTypeRecord, VariantRecord};
use super::SECTION_VERSION;
use crate::chipdb::validate::{field, Site as Place};
use crate::chipdb::{ChipDb, ChipDbError, TileTypePod};
use crate::sections::{item, SectionBody, SectionKind, ABSENT};

pub(crate) fn read(
    file: &[u8],
    at: &Range<usize>,
    chipdb: &ChipDb,
) -> Result<DeviceSection, ChipDbError> {
    let version = (SectionKind::Device, SECTION_VERSION);
    let body = SectionBody::open(file, at, "device_section", version)?;
    let header: &Header = body.header()?;
    let at = body.root();
    let section = DeviceSection {
        luts: body.list(&field!(at, Header, luts), &header.luts, |at, record| {
            lut_type(&body, at, record)
        })?,
        tile_types: body.list(
            &field!(at, Header, tile_types),
            &header.tile_types,
            |at, record| tile_type(&body, at, record, chipdb),
        )?,
    };
    check(&section, chipdb)?;
    Ok(section)
}

fn lut_type(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    record: &LutRecord,
) -> Result<LutType, ChipDbError> {
    let lower_output = match record.lower_output {
        ABSENT => None,
        output => Some(body.text(&field!(at, LutRecord, lower_output), output)?),
    };
    Ok(LutType {
        bel_type: body.text(&field!(at, LutRecord, bel_type), record.bel_type)?,
        inputs: body.texts(&field!(at, LutRecord, inputs), &record.inputs)?,
        output: body.text(&field!(at, LutRecord, output), record.output)?,
        lower_output,
        table: body.text(&field!(at, LutRecord, table), record.table)?,
        write_port: body.texts(&field!(at, LutRecord, write_port), &record.write_port)?,
        write_data: body.texts(&field!(at, LutRecord, write_data), &record.write_data)?,
        mode_attributes: body.texts(
            &field!(at, LutRecord, mode_attributes),
            &record.mode_attributes,
        )?,
    })
}

fn tile_type(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    record: &TileTypeRecord,
    chipdb: &ChipDb,
) -> Result<TileType, ChipDbError> {
    let chip_type = item(
        &field!(at, TileTypeRecord, chip_type),
        record.chip_type,
        chipdb.num_tile_types(),
    )?;
    let chip = chipdb.tile_type_by_index(chip_type as i32);
    let sites = body.list(
        &field!(at, TileTypeRecord, sites),
        &record.sites,
        |at, record| site(body, at, record, chip),
    )?;
    let lut_inputs = body.list(
        &field!(at, TileTypeRecord, lut_inputs),
        &record.lut_inputs,
        |at, record| {
            let at = field!(at, SlotRecord, wires);
            body.items(&at, &record.wires, chip.wires.len())
        },
    )?;
    let blocked_pips = body.items(
        &field!(at, TileTypeRecord, blocked_pips),
        &record.blocked_pips,
        chip.pips.len(),
    )?;
    Ok(TileType {
        chip_type,
        sites,
        lut_inputs,
        blocked_pips,
    })
}

fn site(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    record: &SiteRecord,
    chip: &TileTypePod,
) -> Result<Site, ChipDbError> {
    let wires = body.items(
        &field!(at, SiteRecord, wires),
        &record.wires,
        chip.wires.len(),
    )?;
    let variants = body.list(
        &field!(at, SiteRecord, variants),
        &record.variants,
        |at, record| {
            let bels = field!(at, VariantRecord, bels);
            let pips = field!(at, VariantRecord, pips);
            Ok(Variant {
                bels: body.items(&bels, &record.bels, chip.bels.len())?,
                pips: body.items(&pips, &record.pips, chip.pips.len())?,
            })
        },
    )?;
    Ok(Site { wires, variants })
}
