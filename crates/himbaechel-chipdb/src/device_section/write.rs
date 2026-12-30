use std::mem::offset_of;

use super::model::{DeviceSection, LutType, Site, TileType};
use super::records::{Header, LutRecord, SiteRecord, SlotRecord, TileTypeRecord, VariantRecord};
use super::SECTION_VERSION;
use crate::chipdb::relwriter::RelWriter;
use crate::chipdb::RelSlice;
use crate::sections::{Prologue, SectionError, Written, ABSENT};

pub(super) fn encode(section: &DeviceSection) -> Result<Vec<u8>, SectionError> {
    let mut out = RelWriter::new(Vec::new());
    let header = out.push(&[Header {
        prologue: Prologue::new(SECTION_VERSION),
        luts: RelSlice::EMPTY,
        tile_types: RelSlice::EMPTY,
    }]);
    out.lut_types(header + offset_of!(Header, luts), &section.luts)?;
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
                    lower_output: (lut.lower_output.as_ref())
                        .map_or(ABSENT, |output| out.text(output)),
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
                out.indices(blocked_pips, &tile_type.blocked_pips)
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
