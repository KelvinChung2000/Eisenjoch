//! Verilog synthesis with the cells of a technology.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ::eisenjoch::chipdb::ChipDb;
use eisenjoch_synth::{
    Circt, Context, Device, Error, Technology, TechnologyCosts, VerilogSources, MAPPING_PIPELINE,
};
use pyo3::exceptions::PyRuntimeError;
use pyo3::prelude::*;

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
/// `costs` is the file that `measure_costs` gives. Without `passes` the design maps to the BELs
/// of the technology, or under `library_cells` to its cells.
/// Returns the design, as nextpnr JSON or as Verilog, and the notes of the passes.
#[pyfunction]
#[pyo3(signature = (sources, *, top, circt, technology, chipdb, costs, passes=None, library_cells=false, verilog=false))]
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
    passes: Option<String>,
    library_cells: bool,
    verilog: bool,
) -> PyResult<(String, String)> {
    py.detach(move || {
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
        netlist(&context, &sources, &pipeline, verilog).map_err(failed)
    })
}

fn netlist(
    context: &Context<'_>,
    sources: &VerilogSources,
    pipeline: &str,
    verilog: bool,
) -> Result<(String, String), Error> {
    let mut module = context.import_verilog(sources)?;
    let notes = module.run_passes(pipeline)?;
    let design = match verilog {
        true => module.export_verilog(),
        false => module.export_json(),
    };
    Ok((design?, notes))
}
