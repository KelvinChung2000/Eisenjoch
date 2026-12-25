mod allocate_dsps;
mod arith_combine;
mod constant_registers;
mod cover_luts;
mod insert_clock_buffers;
mod insert_pads;
mod legalize_registers;
mod map_arithmetic;
mod map_cells;
mod map_memories;
mod map_memories_to_registers;
mod map_shift_registers;
mod map_truth_tables;
mod match_cells;
mod merge_registers;
mod nets;
mod pins;
mod remove_unused_state;
mod select_once;
mod techmap;

use crate::pass::PassInfo;

pub static PASSES: [PassInfo; 17] = [
    PassInfo::of::<allocate_dsps::AllocateDsps>(),
    PassInfo::of::<arith_combine::ArithCombine>(),
    PassInfo::of::<constant_registers::ConstantRegisters>(),
    PassInfo::of::<cover_luts::CoverLuts>(),
    PassInfo::of::<insert_clock_buffers::InsertClockBuffers>(),
    PassInfo::of::<insert_pads::InsertPads>(),
    PassInfo::of::<legalize_registers::LegalizeRegisters>(),
    PassInfo::of::<map_arithmetic::MapArithmetic>(),
    PassInfo::of::<map_cells::MapCells>(),
    PassInfo::of::<map_memories::MapMemories>(),
    PassInfo::of::<map_memories_to_registers::MapMemoriesToRegisters>(),
    PassInfo::of::<map_shift_registers::MapShiftRegisters>(),
    PassInfo::of::<map_truth_tables::MapTruthTables>(),
    PassInfo::of::<merge_registers::MergeRegisters>(),
    PassInfo::of::<remove_unused_state::RemoveUnusedState>(),
    PassInfo::of::<select_once::SelectOnce>(),
    PassInfo::of::<techmap::Techmap>(),
];

macro_rules! word_level {
    () => {
        "canonicalize,cse,constant-registers,merge-registers,canonicalize,cse,select-once,canonicalize,cse,arith-combine,allocate-dsps,canonicalize,cse"
    };
}

/// The word-level passes that an imported design needs before it is mapped.
pub const DEFAULT_PIPELINE: &str = word_level!();

/// The passes that take an imported design to the cells of a technology.
pub const MAPPING_PIPELINE: &str = concat!(
    word_level!(),
    ",remove-unused-state,map-memories,map-memories-to-registers",
    ",constant-registers,canonicalize,cse,remove-unused-state,canonicalize,cse",
    ",techmap{map=memories},canonicalize,cse",
    ",map-cells,constant-registers,remove-unused-state,canonicalize,cse",
    ",techmap{map=cells},canonicalize,cse",
    ",map-shift-registers,remove-unused-state,canonicalize,cse",
    ",techmap{map=shift_registers},canonicalize,cse",
    ",map-arithmetic,canonicalize,cse,techmap{map=arithmetic}",
    ",legalize-registers,techmap{map=registers},canonicalize,cse",
    ",hw.module(hw-aggregate-to-comb,convert-comb-to-synth{additional-legal-ops=comb.add,comb.sub,comb.mul,comb.icmp})",
    ",cse,canonicalize,cover-luts,map-truth-tables,techmap{map=luts}",
    ",insert-pads,insert-clock-buffers,canonicalize",
);
