#![allow(dead_code)]

use std::collections::HashMap;
use std::fs;
use std::iter::repeat_n;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use circt_ir::{Capacity, Circt, Context, TargetCosts, Technology, TechnologyCosts};

pub const XC7: &str = "technologies/xc7";
pub const FABULOUS: &str = "technologies/fabulous";

/// The technologies of the tests that have what the costs need.
const WITH_COSTS: [&str; 5] = [
    "tests/technologies/logic-only",
    "tests/technologies/one-of-each",
    "tests/technologies/several-multipliers",
    "tests/technologies/small-multiplier",
    "tests/technologies/two-products",
];

pub fn circt_root() -> PathBuf {
    std::env::var_os("CIRCT_ROOT")
        .expect("set CIRCT_ROOT")
        .into()
}

pub fn circt() -> &'static Circt {
    static CIRCT: OnceLock<Circt> = OnceLock::new();
    CIRCT.get_or_init(|| unsafe { Circt::load(&circt_root()) }.unwrap())
}

/// The technology in a directory of this crate.
pub fn technology_in(directory: &str) -> Arc<Technology> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(directory);
    Arc::new(Technology::load(&directory).unwrap())
}

/// Runs the pass with a technology whose cell `$cell` has these files, and returns the
/// error.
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

/// The device of the tests with the cells of a technology.
fn device(directory: &str, technology: &Technology) -> Capacity {
    let capacity = match directory {
        XC7 => technology.device("xc7a100t"),
        FABULOUS => {
            let bels = [
                ("FABULOUS_LC", 10_000),
                ("MULADD", 100),
                ("RegFile_32x4", 200),
            ];
            technology.capacity(
                bels.into_iter()
                    .flat_map(|(bel, count)| repeat_n(bel, count)),
            )
        }
        _ => technology.device("test"),
    };
    capacity.unwrap()
}

/// What operators cost with the technology in a directory of this crate.
pub fn costs_in(directory: &str) -> Arc<TechnologyCosts> {
    static KNOWN: Mutex<Option<HashMap<String, Arc<TechnologyCosts>>>> = Mutex::new(None);
    let mut known = KNOWN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let known = known.get_or_insert_default();
    let costs = known.entry(directory.to_owned()).or_insert_with(|| {
        let technology = technology_in(directory);
        let capacity = device(directory, &technology);
        Arc::new(TechnologyCosts::measure(circt(), &technology, capacity).unwrap())
    });
    Arc::clone(costs)
}

pub fn xc7a100t() -> Arc<dyn TargetCosts> {
    costs_in(XC7)
}

/// A context for the cells of a technology. A technology that lacks what the costs need
/// takes those of a 7-series device.
pub fn context_in(directory: &str) -> Context<'static> {
    let has_costs = [XC7, FABULOUS].iter().chain(&WITH_COSTS);
    let costs = match has_costs.copied().any(|known| known == directory) {
        true => costs_in(directory),
        false => costs_in(XC7),
    };
    Context::new(circt(), costs).with_technology(technology_in(directory))
}
