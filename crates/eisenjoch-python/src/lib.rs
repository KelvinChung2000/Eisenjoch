//! PyO3 bindings for Eisenjoch, imported as `import eisenjoch`.

mod context;
mod reports;

use pyo3::prelude::*;

use context::PyContext;
use reports::{
    PyBackAnnotation, PyCellDelays, PyFasmFeature, PyInterconnectDelay, PyIopathDelay,
    PyTimingCheck, PyTimingReport, PyUtilizationReport,
};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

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
    Ok(())
}
