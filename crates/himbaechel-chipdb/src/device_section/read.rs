use std::mem::offset_of;
use std::ops::Range;

use super::check::check;
use super::model::{
    ConfiguredCell, Contexts, DeviceSection, LogicCell, LutType, OptionalPin, PipChains,
    RegisterCell, Site, TableCell, TileType, Variant,
};
use super::records::{
    ConfiguredCellRecord, Header, LevelRecord, LogicCellRecord, LutRecord, OptionalPinRecord,
    PairRecord, RegisterCellRecord, SiteRecord, SlotRecord, TableCellRecord, TileTypeRecord,
    VariantRecord,
};
use super::SECTION_VERSION;
use crate::chipdb::validate::{field, Site as Place};
use crate::chipdb::{ChipDb, ChipDbError, RawRecords, RelSlice, TileTypePod};
use crate::sections::{decode, item, SectionBody, SectionKind, ABSENT};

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
        logic_cells: body.list(
            &field!(at, Header, logic_cells),
            &header.logic_cells,
            |at, record| logic_cell(&body, at, record),
        )?,
        clock_buffers: body.texts(&field!(at, Header, clock_buffers), &header.clock_buffers)?,
        sparse_switches: flag(&field!(at, Header, sparse_switches), header.sparse_switches)?,
        contexts: optional_text(
            &body,
            &field!(at, Header, crossing_wire_type),
            header.crossing_wire_type,
        )?
        .map(|crossing_wire_type| Contexts {
            count: header.contexts,
            crossing_wire_type,
        }),
        tile_types: body.list(
            &field!(at, Header, tile_types),
            &header.tile_types,
            |at, record| tile_type(&body, at, record, chipdb),
        )?,
    };
    check(&section, chipdb)?;
    Ok(section)
}

fn flag(at: &Place<'_>, value: u32) -> Result<bool, ChipDbError> {
    decode(at, &[false, true], value)
}

fn optional_text(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    id: u32,
) -> Result<Option<String>, ChipDbError> {
    match id {
        ABSENT => Ok(None),
        id => body.text(at, id).map(Some),
    }
}

fn pairs(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    records: &RelSlice<PairRecord>,
) -> Result<Vec<(String, String)>, ChipDbError> {
    body.list(at, records, |at, record| {
        let from = body.text(&field!(at, PairRecord, from), record.from)?;
        Ok((from, body.text(&field!(at, PairRecord, to), record.to)?))
    })
}

fn levels(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    records: &RelSlice<LevelRecord>,
) -> Result<Vec<(String, bool)>, ChipDbError> {
    body.list(at, records, |at, record| {
        let name = body.text(&field!(at, LevelRecord, name), record.name)?;
        Ok((name, flag(&field!(at, LevelRecord, high), record.high)?))
    })
}

fn lut_type(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    record: &LutRecord,
) -> Result<LutType, ChipDbError> {
    let lower_output = field!(at, LutRecord, lower_output);
    Ok(LutType {
        bel_type: body.text(&field!(at, LutRecord, bel_type), record.bel_type)?,
        inputs: body.texts(&field!(at, LutRecord, inputs), &record.inputs)?,
        output: body.text(&field!(at, LutRecord, output), record.output)?,
        lower_output: optional_text(body, &lower_output, record.lower_output)?,
        table: body.text(&field!(at, LutRecord, table), record.table)?,
        write_port: body.texts(&field!(at, LutRecord, write_port), &record.write_port)?,
        write_data: body.texts(&field!(at, LutRecord, write_data), &record.write_data)?,
        mode_attributes: body.texts(
            &field!(at, LutRecord, mode_attributes),
            &record.mode_attributes,
        )?,
    })
}

fn logic_cell(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    record: &LogicCellRecord,
) -> Result<LogicCell, ChipDbError> {
    let text = |place: Place<'_>, id| body.text(&place, id);
    Ok(LogicCell {
        bel_type: text(field!(at, LogicCellRecord, bel_type), record.bel_type)?,
        table: text(field!(at, LogicCellRecord, table), record.table)?,
        output: text(field!(at, LogicCellRecord, output), record.output)?,
        register: text(field!(at, LogicCellRecord, register), record.register)?,
        reserved_prefix: optional_text(
            body,
            &field!(at, LogicCellRecord, reserved_prefix),
            record.reserved_prefix,
        )?,
        inputs: body.texts(&field!(at, LogicCellRecord, inputs), &record.inputs)?,
        optional_pins: body.list(
            &field!(at, LogicCellRecord, optional_pins),
            &record.optional_pins,
            |at, record| optional_pin(body, at, record),
        )?,
        timing_suffixes: pairs(
            body,
            &field!(at, LogicCellRecord, timing_suffixes),
            &record.timing_suffixes,
        )?,
        tables: body.list(
            &field!(at, LogicCellRecord, tables),
            &record.tables,
            |at, record| table_cell(body, at, record),
        )?,
        registers: body.list(
            &field!(at, LogicCellRecord, registers),
            &record.registers,
            |at, record| register_cell(body, at, record),
        )?,
        configured: body.list(
            &field!(at, LogicCellRecord, configured),
            &record.configured,
            |at, record| {
                let cell_type = field!(at, ConfiguredCellRecord, cell_type);
                let ports = field!(at, ConfiguredCellRecord, ports);
                Ok(ConfiguredCell {
                    cell_type: body.text(&cell_type, record.cell_type)?,
                    ports: pairs(body, &ports, &record.ports)?,
                })
            },
        )?,
    })
}

fn optional_pin(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    record: &OptionalPinRecord,
) -> Result<OptionalPin, ChipDbError> {
    let output = field!(at, OptionalPinRecord, output);
    Ok(OptionalPin {
        pin: body.text(&field!(at, OptionalPinRecord, pin), record.pin)?,
        parameter: body.text(&field!(at, OptionalPinRecord, parameter), record.parameter)?,
        set: flag(&field!(at, OptionalPinRecord, set), record.set)?,
        output: optional_text(body, &output, record.output)?,
    })
}

fn table_cell(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    record: &TableCellRecord,
) -> Result<TableCell, ChipDbError> {
    let settings = field!(at, TableCellRecord, settings);
    let parameters = field!(at, TableCellRecord, parameters);
    Ok(TableCell {
        cell_type: body.text(&field!(at, TableCellRecord, cell_type), record.cell_type)?,
        inputs: record.inputs,
        settings: levels(body, &settings, &record.settings)?,
        parameters: pairs(body, &parameters, &record.parameters)?,
    })
}

fn register_cell(
    body: &SectionBody<'_>,
    at: &Place<'_>,
    record: &RegisterCellRecord,
) -> Result<RegisterCell, ChipDbError> {
    let settings = field!(at, RegisterCellRecord, settings);
    Ok(RegisterCell {
        cell_type: body.text(&field!(at, RegisterCellRecord, cell_type), record.cell_type)?,
        data: body.text(&field!(at, RegisterCellRecord, data), record.data)?,
        ports: pairs(body, &field!(at, RegisterCellRecord, ports), &record.ports)?,
        ties: levels(body, &field!(at, RegisterCellRecord, ties), &record.ties)?,
        settings: levels(body, &settings, &record.settings)?,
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
    let pips = |at: Place<'_>, pips| body.items(&at, pips, chip.pips.len());
    let chains = PipChains {
        starts: pips(
            field!(at, TileTypeRecord, chain_starts),
            &record.chain_starts,
        )?,
        middles: pips(
            field!(at, TileTypeRecord, chain_middles),
            &record.chain_middles,
        )?,
        ends: pips(field!(at, TileTypeRecord, chain_ends), &record.chain_ends)?,
    };
    Ok(TileType {
        chip_type,
        sites,
        lut_inputs,
        blocked_pips: pips(
            field!(at, TileTypeRecord, blocked_pips),
            &record.blocked_pips,
        )?,
        chains,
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
