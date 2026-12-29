mod allocate_dsps;
mod arith_combine;
mod body;
mod constant_registers;
pub(crate) mod cover_luts;
mod insert_clock_buffers;
mod insert_pads;
mod legalize_registers;
pub(crate) mod map_cells;
mod map_constructions;
mod map_memories;
mod map_memories_to_registers;
mod map_shift_registers;
mod map_truth_tables;
mod match_cells;
mod merge_registers;
mod narrow_state;
mod nets;
mod pins;
mod prove_constants;
mod remove_unused_state;
mod select_once;
mod techmap;

use crate::pass::PassInfo;

pub static PASSES: [PassInfo; 18] = [
    PassInfo::of::<allocate_dsps::AllocateDsps>(),
    PassInfo::of::<arith_combine::ArithCombine>(),
    PassInfo::of::<constant_registers::ConstantRegisters>(),
    PassInfo::of::<cover_luts::CoverLuts>(),
    PassInfo::of::<insert_clock_buffers::InsertClockBuffers>(),
    PassInfo::of::<insert_pads::InsertPads>(),
    PassInfo::of::<legalize_registers::LegalizeRegisters>(),
    PassInfo::of::<map_cells::MapCells>(),
    PassInfo::of::<map_constructions::MapConstructions>(),
    PassInfo::of::<map_memories::MapMemories>(),
    PassInfo::of::<map_memories_to_registers::MapMemoriesToRegisters>(),
    PassInfo::of::<map_shift_registers::MapShiftRegisters>(),
    PassInfo::of::<map_truth_tables::MapTruthTables>(),
    PassInfo::of::<merge_registers::MergeRegisters>(),
    PassInfo::of::<prove_constants::ProveConstants>(),
    PassInfo::of::<remove_unused_state::RemoveUnusedState>(),
    PassInfo::of::<select_once::SelectOnce>(),
    PassInfo::of::<techmap::Techmap>(),
];

macro_rules! word_level {
    () => {
        "canonicalize,cse,constant-registers,canonicalize,cse,prove-constants,canonicalize,cse,merge-registers,canonicalize,cse,select-once,canonicalize,cse,arith-combine"
    };
}

macro_rules! dsps {
    () => {
        "allocate-dsps,canonicalize,cse"
    };
}

macro_rules! memories {
    () => {
        "remove-unused-state,map-memories,map-memories-to-registers,constant-registers,canonicalize,cse,remove-unused-state,canonicalize,cse"
    };
}

macro_rules! logic {
    () => {
        "hw.module(hw-aggregate-to-comb,convert-comb-to-synth{additional-legal-ops=comb.add,comb.sub,comb.mul,comb.icmp}),cse,canonicalize"
    };
}

macro_rules! clean_logic {
    () => {
        concat!("canonicalize,cse,", logic!())
    };
}

/// The passes that take the memories of small designs to cells, for the costs.
pub(crate) const SAMPLE_MEMORIES: &str = memories!();

/// The same for a technology without memory cells.
pub(crate) const SAMPLE_MEMORIES_IN_REGISTERS: &str = "map-memories-to-registers,canonicalize,cse";

/// The passes that take the rest to described cells.
pub(crate) const SAMPLE_CELLS: &str = concat!(
    "techmap{map=cells},canonicalize,cse,map-cells,remove-unused-state,canonicalize,cse",
    ",map-constructions,legalize-registers,canonicalize,cse",
);

/// The passes that take them from there to the cells of the technology and to logic.
pub(crate) const SAMPLE_LOGIC: &str = concat!("techmap{map=cells},", clean_logic!());

/// The passes that take a design with only cells of the technology to logic.
pub(crate) const CLEAN_LOGIC: &str = clean_logic!();

/// The word-level passes that an imported design needs before it is mapped.
pub const DEFAULT_PIPELINE: &str = concat!(word_level!(), ",", dsps!());

/// The passes that take an imported design to the cells of a technology. Products take the
/// blocks and the LUT sites that memories leave.
pub const MAPPING_PIPELINE: &str = concat!(
    word_level!(),
    ",canonicalize,cse,",
    memories!(),
    ",techmap{map=cells},canonicalize,cse,",
    dsps!(),
    ",map-cells,constant-registers,remove-unused-state,canonicalize,cse",
    ",techmap{map=cells},canonicalize,cse",
    ",map-shift-registers,remove-unused-state,canonicalize,cse",
    ",techmap{map=cells},canonicalize,cse",
    ",map-constructions,canonicalize,cse",
    ",legalize-registers,techmap{map=cells},canonicalize,cse",
    ",",
    logic!(),
    ",cover-luts,map-truth-tables,insert-pads,insert-clock-buffers",
    ",techmap{map=cells},canonicalize",
);
