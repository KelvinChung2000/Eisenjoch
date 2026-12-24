mod arith_combine;
mod recover_memories;

use crate::pass::PassInfo;

pub static PASSES: [PassInfo; 2] = [
    PassInfo::of::<arith_combine::ArithCombine>(),
    PassInfo::of::<recover_memories::RecoverMemories>(),
];
