use crate::chipdb::RelSlice;
use crate::sections::{records, Prologue};

records! {
    Header {
        prologue: Prologue,
        luts: RelSlice<LutRecord>,
        tile_types: RelSlice<TileTypeRecord>,
    }
    LutRecord {
        bel_type: u32,
        output: u32,
        lower_output: u32,
        table: u32,
        inputs: RelSlice<u32>,
        write_port: RelSlice<u32>,
        write_data: RelSlice<u32>,
        mode_attributes: RelSlice<u32>,
    }
    TileTypeRecord {
        chip_type: u32,
        sites: RelSlice<SiteRecord>,
        lut_inputs: RelSlice<SlotRecord>,
        blocked_pips: RelSlice<u32>,
    }
    SiteRecord { wires: RelSlice<u32>, variants: RelSlice<VariantRecord> }
    VariantRecord { bels: RelSlice<u32>, pips: RelSlice<u32> }
    SlotRecord { wires: RelSlice<u32> }
}
