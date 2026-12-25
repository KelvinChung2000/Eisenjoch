mod allocate_dsps;
mod arith_combine;
mod constant_registers;
mod cover_luts;
mod insert_clock_buffers;
mod insert_pads;
mod legalize_registers;
mod map_arithmetic;
mod map_memories;
mod map_memories_to_registers;
mod map_multipliers;
mod map_truth_tables;
mod merge_registers;
mod nets;
mod pins;
mod remove_unused_state;
mod select_once;
mod techmap;

use crate::pass::PassInfo;

pub static PASSES: [PassInfo; 16] = [
    PassInfo::of::<allocate_dsps::AllocateDsps>(),
    PassInfo::of::<arith_combine::ArithCombine>(),
    PassInfo::of::<constant_registers::ConstantRegisters>(),
    PassInfo::of::<cover_luts::CoverLuts>(),
    PassInfo::of::<insert_clock_buffers::InsertClockBuffers>(),
    PassInfo::of::<insert_pads::InsertPads>(),
    PassInfo::of::<legalize_registers::LegalizeRegisters>(),
    PassInfo::of::<map_arithmetic::MapArithmetic>(),
    PassInfo::of::<map_memories::MapMemories>(),
    PassInfo::of::<map_memories_to_registers::MapMemoriesToRegisters>(),
    PassInfo::of::<map_multipliers::MapMultipliers>(),
    PassInfo::of::<map_truth_tables::MapTruthTables>(),
    PassInfo::of::<merge_registers::MergeRegisters>(),
    PassInfo::of::<remove_unused_state::RemoveUnusedState>(),
    PassInfo::of::<select_once::SelectOnce>(),
    PassInfo::of::<techmap::Techmap>(),
];

/// The word-level passes that an imported design needs before it is mapped.
pub const DEFAULT_PIPELINE: &str = "canonicalize,cse,constant-registers,merge-registers,canonicalize,cse,select-once,canonicalize,cse,arith-combine,allocate-dsps,canonicalize,cse";
