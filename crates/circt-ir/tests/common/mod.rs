use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use circt_ir::{Circt, Context, TargetCosts, Technology, Xc7};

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

/// Runs the pass with a technology whose cell `$cell` has these files, and returns the
/// error.
#[allow(dead_code)]
pub fn error_of_cell(manifest: &str, cell: &str, map: &str, source: &str, pass: &str) -> String {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    fs::create_dir(path.join("cells")).unwrap();
    let files = [
        ("technology.toml", manifest),
        (
            "cells.v",
            "(* blackbox *) module BUF (output O, input I); endmodule",
        ),
        ("cells/cell.v", cell),
        ("cells/cell_map.v", map),
    ];
    for (name, text) in files {
        fs::write(path.join(name), text).unwrap();
    }
    let technology = match Technology::load(path) {
        Ok(technology) => Arc::new(technology),
        Err(error) => return error.to_string(),
    };
    let context = Context::new(circt(), xc7a100t()).with_technology(technology);
    let mut module = context.parse(source).unwrap();
    match module.run_passes(pass) {
        Ok(_) => String::from("The cell is usable."),
        Err(error) => error.to_string(),
    }
}
