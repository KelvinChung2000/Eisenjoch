//! What the conversions of `eisenjoch.chipdb` share.

use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyString};

pyo3::import_exception!(eisenjoch.chipdb, DeviceDatabaseError);

/// The attribute of a Python object, as the type that its place needs.
macro_rules! field {
    ($source:expr, $name:literal) => {
        $crate::conversions::read_field($source, pyo3::intern!($source.py(), $name))
    };
}
pub(crate) use field;

pub(crate) fn python_bytes(
    py: Python<'_>,
    bytes: Result<Vec<u8>, impl std::error::Error>,
) -> PyResult<Bound<'_, PyBytes>> {
    bytes
        .map(|bytes| PyBytes::new(py, &bytes))
        .map_err(|error| database_error(&error))
}

pub(crate) fn read_field<'py, T: FromPyObjectOwned<'py>>(
    source: &Bound<'py, PyAny>,
    name: &Bound<'py, PyString>,
) -> PyResult<T> {
    source.getattr(name)?.extract().map_err(Into::into)
}

pub(crate) fn read_all<'py, T>(
    items: &Bound<'py, PyAny>,
    read: impl Fn(&Bound<'py, PyAny>) -> PyResult<T>,
) -> PyResult<Vec<T>> {
    items.try_iter()?.map(|item| read(&item?)).collect()
}

pub(crate) fn database_error(error: &impl std::error::Error) -> PyErr {
    DeviceDatabaseError::new_err(error.to_string())
}
