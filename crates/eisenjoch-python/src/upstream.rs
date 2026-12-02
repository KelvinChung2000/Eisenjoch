//! The `nextpnr` flow: run upstream Himbächel through the native bridge.

use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;

use nextpnr_upstream::{
    Nextpnr, Placer as UpstreamPlacer, Request, Router as UpstreamRouter, Stage,
};
use std::path::PathBuf;

/// Run the upstream Himbächel flow using a trusted bridge library and chipdb.
#[pyfunction(signature = (*, library, device, chipdb, input, output, placer=None, router=None, seed=1, stop_after="route"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_upstream(
    py: Python<'_>,
    library: PathBuf,
    device: &str,
    chipdb: PathBuf,
    input: PathBuf,
    output: PathBuf,
    placer: Option<&str>,
    router: Option<&str>,
    seed: u64,
    stop_after: &str,
) -> PyResult<()> {
    let placer = match placer {
        Some("heap") => Some(UpstreamPlacer::Heap),
        Some("sa") => Some(UpstreamPlacer::Sa),
        Some(other) => {
            return Err(PyValueError::new_err(format!(
                "Unknown upstream placer: {other}"
            )))
        }
        None => None,
    };
    let router = match router {
        Some("router1") => Some(UpstreamRouter::Router1),
        Some("router2") => Some(UpstreamRouter::Router2),
        Some(other) => {
            return Err(PyValueError::new_err(format!(
                "Unknown upstream router: {other}"
            )))
        }
        None => None,
    };
    let stop_after = match stop_after {
        "pack" => Stage::Pack,
        "place" => Stage::Place,
        "route" => Stage::Route,
        other => {
            return Err(PyValueError::new_err(format!(
                "Unknown upstream stage: {other}"
            )))
        }
    };
    let request = Request {
        device,
        chipdb: &chipdb,
        input: &input,
        output: &output,
        placer,
        router,
        seed,
        stop_after,
    };
    py.detach(|| unsafe { Nextpnr::load(&library)?.run(&request) })
        .map_err(|error| PyRuntimeError::new_err(error.to_string()))
}
