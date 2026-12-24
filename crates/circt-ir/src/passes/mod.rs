mod allocate_dsps;
mod arith_combine;
mod merge_registers;

use crate::pass::PassInfo;

pub static PASSES: [PassInfo; 3] = [
    PassInfo::of::<allocate_dsps::AllocateDsps>(),
    PassInfo::of::<arith_combine::ArithCombine>(),
    PassInfo::of::<merge_registers::MergeRegisters>(),
];

/// The word-level passes that an imported design needs before it is mapped.
pub const DEFAULT_PIPELINE: &str = "canonicalize,cse,merge-registers,canonicalize,cse,arith-combine,allocate-dsps,canonicalize,cse";
