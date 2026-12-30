use std::mem::offset_of;

use super::model::{DeviceSection, LogicCell, LutType, Site, TileType};
use super::records::{
    ConfiguredCellRecord, Header, LevelRecord, LogicCellRecord, LutRecord, OptionalPinRecord,
    PairRecord, RegisterCellRecord, SiteRecord, SlotRecord, TableCellRecord, TileTypeRecord,
    VariantRecord,
};
use super::SECTION_VERSION;
use crate::chipdb::relwriter::RelWriter;
use crate::chipdb::RelSlice;
use crate::sections::{Prologue, SectionError, Written, ABSENT};

pub(super) fn encode(section: &DeviceSection) -> Result<Vec<u8>, SectionError> {
    let mut out = RelWriter::new(Vec::new());
    let contexts = section.contexts.as_ref();
    let crossing_wire_type =
        contexts.map_or(ABSENT, |contexts| out.text(&contexts.crossing_wire_type));
    let header = out.push(&[Header {
        prologue: Prologue::new(SECTION_VERSION),
        luts: RelSlice::EMPTY,
        logic_cells: RelSlice::EMPTY,
        clock_buffers: RelSlice::EMPTY,
        sparse_switches: section.sparse_switches.into(),
        contexts: contexts.map_or(0, |contexts| contexts.count),
        crossing_wire_type,
        tile_types: RelSlice::EMPTY,
    }]);
    out.lut_types(header + offset_of!(Header, luts), &section.luts)?;
    out.logic_cells(
        header + offset_of!(Header, logic_cells),
        &section.logic_cells,
    )?;
    let clock_buffers = header + offset_of!(Header, clock_buffers);
    out.texts(clock_buffers, &section.clock_buffers)?;
    out.device_types(header + offset_of!(Header, tile_types), &section.tile_types)?;
    out.finish(header)
}

impl<'a> RelWriter<'a> {
    fn lut_types(&mut self, field: usize, luts: &'a [LutType]) -> Written {
        self.link_records(
            field,
            luts.iter(),
            |out, lut| {
                Ok(LutRecord {
                    bel_type: out.text(&lut.bel_type),
                    output: out.text(&lut.output),
                    lower_output: out.optional_text(lut.lower_output.as_ref()),
                    table: out.text(&lut.table),
                    inputs: RelSlice::EMPTY,
                    write_port: RelSlice::EMPTY,
                    write_data: RelSlice::EMPTY,
                    mode_attributes: RelSlice::EMPTY,
                })
            },
            |out, at, lut| {
                out.texts(at + offset_of!(LutRecord, inputs), &lut.inputs)?;
                out.texts(at + offset_of!(LutRecord, write_port), &lut.write_port)?;
                out.texts(at + offset_of!(LutRecord, write_data), &lut.write_data)?;
                let mode_attributes = at + offset_of!(LutRecord, mode_attributes);
                out.texts(mode_attributes, &lut.mode_attributes)
            },
        )
    }

    fn optional_text(&mut self, text: Option<&'a String>) -> u32 {
        text.map_or(ABSENT, |text| self.text(text))
    }

    fn pairs(&mut self, field: usize, pairs: &'a [(String, String)]) -> Written {
        let record = |out: &mut Self, (from, to): &'a (String, String)| {
            Ok(PairRecord {
                from: out.text(from),
                to: out.text(to),
            })
        };
        self.link_records(field, pairs.iter(), record, |_, _, _| Ok(()))
    }

    fn levels(&mut self, field: usize, levels: &'a [(String, bool)]) -> Written {
        let record = |out: &mut Self, (name, high): &'a (String, bool)| {
            Ok(LevelRecord {
                name: out.text(name),
                high: (*high).into(),
            })
        };
        self.link_records(field, levels.iter(), record, |_, _, _| Ok(()))
    }

    fn logic_cells(&mut self, field: usize, cells: &'a [LogicCell]) -> Written {
        self.link_records(
            field,
            cells.iter(),
            |out, cell| {
                Ok(LogicCellRecord {
                    bel_type: out.text(&cell.bel_type),
                    table: out.text(&cell.table),
                    output: out.text(&cell.output),
                    register: out.text(&cell.register),
                    reserved_prefix: out.optional_text(cell.reserved_prefix.as_ref()),
                    inputs: RelSlice::EMPTY,
                    optional_pins: RelSlice::EMPTY,
                    timing_suffixes: RelSlice::EMPTY,
                    tables: RelSlice::EMPTY,
                    registers: RelSlice::EMPTY,
                    configured: RelSlice::EMPTY,
                })
            },
            |out, at, cell| {
                out.texts(at + offset_of!(LogicCellRecord, inputs), &cell.inputs)?;
                out.link_records(
                    at + offset_of!(LogicCellRecord, optional_pins),
                    cell.optional_pins.iter(),
                    |out, optional| {
                        Ok(OptionalPinRecord {
                            pin: out.text(&optional.pin),
                            parameter: out.text(&optional.parameter),
                            set: optional.set.into(),
                            output: out.optional_text(optional.output.as_ref()),
                        })
                    },
                    |_, _, _| Written::Ok(()),
                )?;
                let timing_suffixes = at + offset_of!(LogicCellRecord, timing_suffixes);
                out.pairs(timing_suffixes, &cell.timing_suffixes)?;
                out.source_cells(at, cell)
            },
        )
    }

    /// The lists of the cells that become `cell`, whose record is at `at`.
    fn source_cells(&mut self, at: usize, cell: &'a LogicCell) -> Written {
        self.link_records(
            at + offset_of!(LogicCellRecord, tables),
            cell.tables.iter(),
            |out, table| {
                Ok(TableCellRecord {
                    cell_type: out.text(&table.cell_type),
                    inputs: table.inputs,
                    settings: RelSlice::EMPTY,
                    parameters: RelSlice::EMPTY,
                })
            },
            |out, at, table| -> Written {
                out.levels(at + offset_of!(TableCellRecord, settings), &table.settings)?;
                let parameters = at + offset_of!(TableCellRecord, parameters);
                out.pairs(parameters, &table.parameters)
            },
        )?;
        self.link_records(
            at + offset_of!(LogicCellRecord, registers),
            cell.registers.iter(),
            |out, register| {
                Ok(RegisterCellRecord {
                    cell_type: out.text(&register.cell_type),
                    data: out.text(&register.data),
                    ports: RelSlice::EMPTY,
                    ties: RelSlice::EMPTY,
                    settings: RelSlice::EMPTY,
                })
            },
            |out, at, register| -> Written {
                out.pairs(at + offset_of!(RegisterCellRecord, ports), &register.ports)?;
                out.levels(at + offset_of!(RegisterCellRecord, ties), &register.ties)?;
                let settings = at + offset_of!(RegisterCellRecord, settings);
                out.levels(settings, &register.settings)
            },
        )?;
        self.link_records(
            at + offset_of!(LogicCellRecord, configured),
            cell.configured.iter(),
            |out, configured| {
                Ok(ConfiguredCellRecord {
                    cell_type: out.text(&configured.cell_type),
                    ports: RelSlice::EMPTY,
                })
            },
            |out, at, configured| {
                out.pairs(
                    at + offset_of!(ConfiguredCellRecord, ports),
                    &configured.ports,
                )
            },
        )
    }

    fn device_types(&mut self, field: usize, tile_types: &[TileType]) -> Written {
        self.link_records(
            field,
            tile_types.iter(),
            |_, tile_type| {
                Ok(TileTypeRecord {
                    chip_type: tile_type.chip_type,
                    sites: RelSlice::EMPTY,
                    lut_inputs: RelSlice::EMPTY,
                    blocked_pips: RelSlice::EMPTY,
                    chain_starts: RelSlice::EMPTY,
                    chain_middles: RelSlice::EMPTY,
                    chain_ends: RelSlice::EMPTY,
                })
            },
            |out, at, tile_type| {
                out.device_sites(at + offset_of!(TileTypeRecord, sites), &tile_type.sites)?;
                out.link_records(
                    at + offset_of!(TileTypeRecord, lut_inputs),
                    tile_type.lut_inputs.iter(),
                    |_, _| {
                        Ok(SlotRecord {
                            wires: RelSlice::EMPTY,
                        })
                    },
                    |out, at, wires| out.indices(at + offset_of!(SlotRecord, wires), wires),
                )?;
                let blocked_pips = at + offset_of!(TileTypeRecord, blocked_pips);
                out.indices(blocked_pips, &tile_type.blocked_pips)?;
                let chains = &tile_type.chains;
                let middles = at + offset_of!(TileTypeRecord, chain_middles);
                out.indices(
                    at + offset_of!(TileTypeRecord, chain_starts),
                    &chains.starts,
                )?;
                out.indices(middles, &chains.middles)?;
                out.indices(at + offset_of!(TileTypeRecord, chain_ends), &chains.ends)
            },
        )
    }

    fn device_sites(&mut self, field: usize, sites: &[Site]) -> Written {
        self.link_records(
            field,
            sites.iter(),
            |_, _| {
                Ok(SiteRecord {
                    wires: RelSlice::EMPTY,
                    variants: RelSlice::EMPTY,
                })
            },
            |out, at, site| {
                out.indices(at + offset_of!(SiteRecord, wires), &site.wires)?;
                out.link_records(
                    at + offset_of!(SiteRecord, variants),
                    site.variants.iter(),
                    |_, _| {
                        Ok(VariantRecord {
                            bels: RelSlice::EMPTY,
                            pips: RelSlice::EMPTY,
                        })
                    },
                    |out, at, variant| {
                        out.indices(at + offset_of!(VariantRecord, bels), &variant.bels)?;
                        out.indices(at + offset_of!(VariantRecord, pips), &variant.pips)
                    },
                )
            },
        )
    }

    fn indices(&mut self, field: usize, indices: &[u32]) -> Written {
        self.link(field, indices)?;
        Ok(())
    }
}
