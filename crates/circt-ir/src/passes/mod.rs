mod allocate_dsps;
mod arith_combine;
mod recover_memories;

use crate::pass::PassInfo;

pub static PASSES: [PassInfo; 3] = [
    PassInfo::of::<allocate_dsps::AllocateDsps>(),
    PassInfo::of::<arith_combine::ArithCombine>(),
    PassInfo::of::<recover_memories::RecoverMemories>(),
];

/// The word-level passes that an imported design needs before it is mapped.
pub const DEFAULT_PIPELINE: &str =
    "canonicalize,cse,recover-memories,arith-combine,allocate-dsps,canonicalize,cse";
