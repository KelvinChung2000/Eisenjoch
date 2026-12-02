//! PyO3 Python bindings for the Eisenjoch FPGA place-and-route tool.
//!
//! Exposes the Rust implementation as `import eisenjoch` in Python.

mod context;
mod reports;
mod upstream;

use pyo3::prelude::*;

use context::PyContext;
use reports::{
    PyBackAnnotation, PyCellDelays, PyFasmFeature, PyInterconnectDelay, PyIopathDelay,
    PyTimingCheck, PyTimingReport, PyUtilizationReport,
};
use upstream::run_upstream;

/// The `eisenjoch` Python module.
#[pymodule]
fn eisenjoch(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<PyContext>()?;
    m.add("RustContext", m.getattr("Context")?)?;
    m.add_class::<PyTimingReport>()?;
    m.add_class::<PyUtilizationReport>()?;
    m.add_class::<PyBackAnnotation>()?;
    m.add_class::<PyCellDelays>()?;
    m.add_class::<PyIopathDelay>()?;
    m.add_class::<PyTimingCheck>()?;
    m.add_class::<PyInterconnectDelay>()?;
    m.add_class::<PyFasmFeature>()?;
    m.add_function(wrap_pyfunction!(run_upstream, m)?)?;
    Ok(())
}
