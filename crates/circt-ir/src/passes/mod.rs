mod recover_memories;

use crate::pass::PassInfo;

pub static PASSES: [PassInfo; 1] = [PassInfo::of::<recover_memories::RecoverMemories>()];
