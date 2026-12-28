#![allow(dead_code)]

pub mod fabric;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use circt_ir::{Circt, Context, Device, TargetCosts, Technology, TechnologyCosts};
use fabric::{database, Bels};
use tempfile::TempDir;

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

/// Makes a copy of a technology in a directory of this crate. `change` gets the name and the
/// text of each file.
pub fn copy_with(directory: &str, change: impl Fn(&str, String) -> String) -> TempDir {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(directory);
    let copy = tempfile::tempdir().unwrap();
    fs::create_dir(copy.path().join("cells")).unwrap();
    let above = format!("\"{}/../", source.display());
    for folder in ["", "cells/"] {
        for entry in fs::read_dir(source.join(folder)).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_file() {
                let name = format!("{folder}{}", entry.file_name().display());
                let text = fs::read_to_string(entry.path()).unwrap();
                let text = match name.as_str() {
                    "technology.toml" => text.replace("\"../", &above),
                    _ => text,
                };
                fs::write(copy.path().join(&name), change(&name, text)).unwrap();
            }
        }
    }
    copy
}

/// The technology in a directory of this crate.
pub fn technology_in(directory: &str) -> Arc<Technology> {
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join(directory);
    Arc::new(Technology::load(&directory).unwrap())
}

/// A black box for the LUTs of `lut_entry`.
pub const LUT4: &str = "(* blackbox, area = 1, bel = \"LUT4\", net_delay = 0 *) \
    module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3); endmodule";

/// The LUTs of a manifest in another directory.
pub fn lut_entry() -> String {
    let root = env!("CARGO_MANIFEST_DIR");
    format!(
        "[cells.lut]
         function = \"{root}/technologies/common/lut.v\"
         map = \"{root}/tests/technologies/one-of-each/lut_map.v\"
         shapes = [{{ WIDTH = 1 }}, {{ WIDTH = 2 }}, {{ WIDTH = 3 }}, {{ WIDTH = 4 }}]"
    )
}

/// The files of a technology with one cell and the LUTs of `lut_entry`.
#[derive(Clone, Copy)]
pub struct CellFiles<'t> {
    pub manifest: &'t str,
    pub black_boxes: &'t str,
    pub function: &'t str,
    pub map: &'t str,
}

/// Runs the pass with a technology of these files, and returns the error.
pub fn error_of_cell(files: CellFiles<'_>, source: &str, pass: &str) -> String {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path();
    fs::create_dir(path.join("cells")).unwrap();
    let delays = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/technologies/ice40/timing.sdf"
    );
    let manifest = format!("timing = \"{delays}\"\n{}\n{}", files.manifest, lut_entry());
    let black_boxes = format!("{}\n{LUT4}", files.black_boxes);
    let files = [
        ("technology.toml", manifest.as_str()),
        ("cells.v", &black_boxes),
        ("cells/cell.v", files.function),
        ("cells/cell_map.v", files.map),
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

/// A 7-series device with chains of a fixed length, where a part of the LUT sites can hold
/// a memory.
pub fn seven_series(sites: usize, memory_sites: usize, dsps: usize, rams: usize) -> [Bels; 5] {
    [
        Bels::new("SLICE_LUTX", 2 * (sites - memory_sites)),
        Bels::new("SLICE_LUTX", 2 * memory_sites).with_pin("WE"),
        Bels::new("CARRY4", 100).linked("CO3", "CIN", 50),
        Bels::new("DSP48E1_DSP48E1", dsps).linked("PCOUT0", "PCIN0", 20),
        Bels::new("RAMB18E1_RAMB18E1", rams),
    ]
}

/// The device of the tests with the cells of a technology.
fn device(directory: &str, technology: &Technology) -> Device {
    let logic_cells = Bels::new("LOGIC_CELL", 10_000).linked("COUT", "CIN", 128);
    let bels = match directory {
        XC7 => seven_series(63_400, 19_000, 240, 270).to_vec(),
        FABULOUS => vec![
            Bels::new("FABULOUS_LC", 10_000).linked("Co", "Ci", 112),
            Bels::new("MULADD", 100),
            Bels::new("RegFile_32x4", 200),
        ],
        "tests/technologies/logic-only" => vec![
            Bels::new("LOGIC_CELL", 10_000),
            Bels::new("CARRY4", 100).linked("CO3", "CIN", 50),
        ],
        "tests/technologies/one-of-each" => vec![
            Bels::new("LUT4", 10_000).linked("CO", "CI", 64),
            Bels::new("MUL16", 50),
            Bels::new("RAM1K16", 50),
        ],
        "tests/technologies/several-multipliers" => vec![
            logic_cells,
            Bels::new("MULTIPLIER_9", 200),
            Bels::new("MULTIPLIER_18", 111),
            Bels::new("MULTIPLIER_27", 50).linked("PCOUT", "PCIN", 8),
        ],
        "tests/technologies/small-multiplier" => vec![logic_cells, Bels::new("MULTIPLIER", 100)],
        "tests/technologies/two-products" => vec![logic_cells, Bels::new("TWO_PRODUCTS", 100)],
        _ => panic!("`{directory}` has no device. Add one here."),
    };
    technology.device(&database(&bels)).unwrap()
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
        let device = device(directory, &technology);
        Arc::new(TechnologyCosts::measure(circt(), &technology, device).unwrap())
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
