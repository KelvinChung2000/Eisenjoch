use crate::chipdb::RelSlice;
use crate::sections::{records, Prologue};

records! {
    Header {
        prologue: Prologue,
        luts: RelSlice<LutRecord>,
        logic_cells: RelSlice<LogicCellRecord>,
        clock_buffers: RelSlice<u32>,
        sparse_switches: u32,
        contexts: u32,
        crossing_wire_type: u32,
        tile_types: RelSlice<TileTypeRecord>,
    }
    LogicCellRecord {
        bel_type: u32,
        table: u32,
        output: u32,
        register: u32,
        reserved_prefix: u32,
        inputs: RelSlice<u32>,
        optional_pins: RelSlice<OptionalPinRecord>,
        timing_suffixes: RelSlice<PairRecord>,
        tables: RelSlice<TableCellRecord>,
        registers: RelSlice<RegisterCellRecord>,
        configured: RelSlice<ConfiguredCellRecord>,
    }
    OptionalPinRecord { pin: u32, parameter: u32, set: u32, output: u32 }
    TableCellRecord {
        cell_type: u32,
        inputs: u32,
        settings: RelSlice<LevelRecord>,
        parameters: RelSlice<PairRecord>,
    }
    RegisterCellRecord {
        cell_type: u32,
        data: u32,
        ports: RelSlice<PairRecord>,
        ties: RelSlice<LevelRecord>,
        settings: RelSlice<LevelRecord>,
    }
    ConfiguredCellRecord { cell_type: u32, ports: RelSlice<PairRecord> }
    PairRecord { from: u32, to: u32 }
    LevelRecord { name: u32, high: u32 }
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
        chain_starts: RelSlice<u32>,
        chain_middles: RelSlice<u32>,
        chain_ends: RelSlice<u32>,
    }
    SiteRecord { wires: RelSlice<u32>, variants: RelSlice<VariantRecord> }
    VariantRecord { bels: RelSlice<u32>, pips: RelSlice<u32> }
    SlotRecord { wires: RelSlice<u32> }
}
