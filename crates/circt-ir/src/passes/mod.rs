mod allocate_dsps;
mod arith_combine;

use crate::pass::PassInfo;

pub static PASSES: [PassInfo; 2] = [
    PassInfo::of::<allocate_dsps::AllocateDsps>(),
    PassInfo::of::<arith_combine::ArithCombine>(),
];

/// The word-level passes that an imported design needs before it is mapped.
pub const DEFAULT_PIPELINE: &str = "canonicalize,cse,arith-combine,allocate-dsps,canonicalize,cse";
