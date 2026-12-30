//! PyO3 bindings for Eisenjoch, imported as `import eisenjoch`.

mod context;
mod fasm_names;
mod reports;
mod synthesis;

use ::eisenjoch::placer::opt_trans::config::InitStrategy;
use ::eisenjoch::placer::PlacerKind;
use ::eisenjoch::router::RouterKind;
use eisenjoch_synth::DEFAULT_PIPELINE;
use pyo3::prelude::*;
use strum::VariantNames;

use context::PyContext;
use reports::{
    PyBackAnnotation, PyCellDelays, PyFasmFeature, PyInterconnectDelay, PyIopathDelay,
    PyTimingCheck, PyTimingReport, PyUtilizationReport,
};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[pymodule]
fn eisenjoch(m: &Bound<'_, PyModule>) -> PyResult<()> {
    ::eisenjoch::logging::to_stderr();
    m.add_class::<PyContext>()?;
    m.add_function(wrap_pyfunction!(fasm_names::add_fasm_names, m)?)?;
    m.add_function(wrap_pyfunction!(fasm_names::add_fasm_names_file, m)?)?;
    m.add_function(wrap_pyfunction!(fasm_names::site_settings, m)?)?;
    m.add_function(wrap_pyfunction!(synthesis::measure_costs, m)?)?;
    m.add_function(wrap_pyfunction!(synthesis::synthesise, m)?)?;
    m.add("WORD_LEVEL_PASSES", DEFAULT_PIPELINE)?;
    m.add_class::<PyTimingReport>()?;
    m.add_class::<PyUtilizationReport>()?;
    m.add_class::<PyBackAnnotation>()?;
    m.add_class::<PyCellDelays>()?;
    m.add_class::<PyIopathDelay>()?;
    m.add_class::<PyTimingCheck>()?;
    m.add_class::<PyInterconnectDelay>()?;
    m.add_class::<PyFasmFeature>()?;
    m.add("PLACERS", PlacerKind::VARIANTS)?;
    m.add("ROUTERS", RouterKind::VARIANTS)?;
    m.add("INIT_STRATEGIES", InitStrategy::VARIANTS)?;
    Ok(())
}
