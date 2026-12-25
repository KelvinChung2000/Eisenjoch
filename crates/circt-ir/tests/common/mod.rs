use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use circt_ir::{Circt, TargetCosts, Technology, Xc7};

pub fn circt_root() -> PathBuf {
    std::env::var_os("CIRCT_ROOT")
        .expect("set CIRCT_ROOT")
        .into()
}

pub fn circt() -> &'static Circt {
    static CIRCT: OnceLock<Circt> = OnceLock::new();
    CIRCT.get_or_init(|| unsafe { Circt::load(&circt_root()) }.unwrap())
}

pub fn xc7a100t() -> Arc<dyn TargetCosts> {
    Arc::new(Xc7::XC7A100T)
}

/// The technology in a directory of this crate.
#[allow(dead_code)]
pub fn technology_in(directory: &str) -> Arc<Technology> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(directory);
    Arc::new(Technology::load(&directory).unwrap())
}
