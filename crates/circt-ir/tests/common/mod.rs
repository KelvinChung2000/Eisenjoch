use std::path::PathBuf;
use std::sync::OnceLock;

use circt_ir::Circt;

pub fn circt_root() -> PathBuf {
    std::env::var_os("CIRCT_ROOT")
        .expect("set CIRCT_ROOT")
        .into()
}

pub fn circt() -> &'static Circt {
    static CIRCT: OnceLock<Circt> = OnceLock::new();
    CIRCT.get_or_init(|| unsafe { Circt::load(&circt_root()) }.unwrap())
}
