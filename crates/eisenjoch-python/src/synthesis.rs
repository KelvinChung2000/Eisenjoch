//! Verilog synthesis with the cells of a technology.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ::eisenjoch::chipdb::ChipDb;
use ::eisenjoch::frontend::NetlistForm;
use eisenjoch_synth::{
    Circt, Context, Device, Technology, TechnologyCosts, VerilogSources, MAPPING_PIPELINE,
};
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;

enum OutputForm {
    Netlist(NetlistForm),
    Verilog,
}

impl OutputForm {
    fn of(path: &Path) -> PyResult<Self> {
        match path.extension().and_then(OsStr::to_str) {
            Some("v") => Ok(Self::Verilog),
            Some("json" | "mlir") => Ok(Self::Netlist(NetlistForm::of(path))),
            _ => Err(PyValueError::new_err(format!(
                "the suffix of {} gives no form. End it in .json, .mlir or .v.",
                path.display()
            ))),
        }
    }
}

/// The CIRCT release, a technology and what it can use of a device.
struct Target {
    circt: Circt,
    technology: Arc<Technology>,
    device: Device,
}

impl Target {
    fn load(circt: &Path, technology: &Path, chipdb: &Path) -> PyResult<Self> {
        let circt = unsafe { Circt::load(circt) }.map_err(failed)?;
        let technology = Technology::load(technology).map_err(failed)?;
        let chipdb = ChipDb::load(chipdb).map_err(failed)?;
        let device = technology.device(&chipdb).map_err(failed)?;
        Ok(Self {
            circt,
            technology: Arc::new(technology),
            device,
        })
    }
}

fn failed(error: impl std::fmt::Display) -> PyErr {
    PyRuntimeError::new_err(error.to_string())
}

/// Measure what operators cost with the cells of the technology in `technology`, on the
/// device of `chipdb`. Returns the text of the cost file that `synthesise` reads.
#[pyfunction]
#[pyo3(signature = (*, circt, technology, chipdb))]
pub(crate) fn measure_costs(
    py: Python<'_>,
    circt: PathBuf,
    technology: PathBuf,
    chipdb: PathBuf,
) -> PyResult<String> {
    py.detach(move || {
        let target = Target::load(&circt, &technology, &chipdb)?;
        let costs = TechnologyCosts::measure(&target.circt, &target.technology, target.device);
        Ok(costs.map_err(failed)?.to_json(&target.technology))
    })
}

/// Synthesise the module `top` of Verilog `sources`.
///
/// Without `passes` the design maps to the BELs of the technology, or under `library_cells` to
/// its cells. The suffix of `output` gives its form: `.json` for nextpnr JSON, `.mlir` for the
/// `pnr` dialect or `.v` for Verilog. Returns the notes of the passes.
#[pyfunction]
#[pyo3(signature = (sources, *, top, circt, technology, chipdb, costs, output, passes=None, library_cells=false))]
#[expect(
    clippy::too_many_arguments,
    reason = "Python passes each one by its name"
)]
pub(crate) fn synthesise(
    py: Python<'_>,
    sources: Vec<PathBuf>,
    top: String,
    circt: PathBuf,
    technology: PathBuf,
    chipdb: PathBuf,
    costs: PathBuf,
    output: PathBuf,
    passes: Option<String>,
    library_cells: bool,
) -> PyResult<String> {
    py.detach(move || {
        let form = OutputForm::of(&output)?;
        let target = Target::load(&circt, &technology, &chipdb)?;
        let costs = TechnologyCosts::read(&costs, &target.technology, target.device);
        let costs = Arc::new(costs.map_err(failed)?);
        let pipeline = passes.unwrap_or_else(|| match library_cells {
            true => MAPPING_PIPELINE.to_owned(),
            false => target.technology.placeable_pipeline(),
        });
        let context = Context::new(&target.circt, costs).with_technology(target.technology);
        let sources = VerilogSources {
            files: sources,
            top,
        };
        let mut module = context.import_verilog(&sources).map_err(failed)?;
        let notes = module.run_passes(&pipeline).map_err(failed)?;
        let design = match form {
            OutputForm::Verilog => module.export_verilog(),
            OutputForm::Netlist(NetlistForm::Json) => module.export_json(),
            OutputForm::Netlist(NetlistForm::Mlir) => module.export_mlir(),
        };
        std::fs::write(&output, design.map_err(failed)?).map_err(|error| {
            PyRuntimeError::new_err(format!("cannot write {}: {error}", output.display()))
        })?;
        Ok(notes)
    })
}
