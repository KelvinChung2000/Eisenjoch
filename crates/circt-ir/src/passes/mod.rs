mod arith_combine;
mod recover_memories;
mod strength_reduce;

use crate::pass::PassInfo;

pub static PASSES: [PassInfo; 3] = [
    PassInfo::of::<arith_combine::ArithCombine>(),
    PassInfo::of::<recover_memories::RecoverMemories>(),
    PassInfo::of::<strength_reduce::StrengthReduce>(),
];

/// The word-level passes that an imported design needs before it is mapped.
pub const DEFAULT_PIPELINE: &str =
    "canonicalize,cse,recover-memories,arith-combine,strength-reduce,canonicalize,cse";
