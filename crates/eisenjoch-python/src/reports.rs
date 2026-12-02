//! Read-only report and record classes the `Context` methods return.

use pyo3::prelude::*;

use ::eisenjoch::common::{ClockEdge, DelayT};
use ::eisenjoch::output::fasm;
use ::eisenjoch::sta::{BackAnnotation, DelayBounds};

// ---------------------------------------------------------------------------
// PyTimingReport
// ---------------------------------------------------------------------------

/// Setup and hold summary over all clock domain pairs; `str()` gives the per-pair report.
#[pyclass(name = "TimingReport")]
pub struct PyTimingReport {
    /// Lowest same-clock Fmax in MHz, or None without a same-clock domain pair.
    #[pyo3(get)]
    pub fmax_mhz: Option<f64>,
    /// Worst setup slack in ns, or None without a constrained endpoint.
    #[pyo3(get)]
    pub wns_ns: Option<f64>,
    /// Total negative setup slack in ns.
    #[pyo3(get)]
    pub tns_ns: f64,
    /// Endpoints with negative setup slack, summed over domain pairs.
    #[pyo3(get)]
    pub num_failing: usize,
    /// Constrained setup endpoints, summed over domain pairs.
    #[pyo3(get)]
    pub num_endpoints: usize,
    /// Worst hold slack in ns, or None without a hold check.
    #[pyo3(get)]
    pub hold_wns_ns: Option<f64>,
    /// Total negative hold slack in ns.
    #[pyo3(get)]
    pub hold_tns_ns: f64,
    /// Endpoints with negative hold slack, summed over domain pairs.
    #[pyo3(get)]
    pub num_hold_failing: usize,
    /// Hold-checked endpoints, summed over domain pairs.
    #[pyo3(get)]
    pub num_hold_endpoints: usize,
    /// Utilization, Fmax and critical paths in the JSON schema of nextpnr's --report.
    #[pyo3(get)]
    pub nextpnr_json: String,
    pub(crate) text: String,
}

#[pymethods]
impl PyTimingReport {
    fn __repr__(&self) -> String {
        let optional = |value: Option<f64>| value.map_or("None".to_owned(), |v| format!("{v:.3}"));
        format!(
            "TimingReport(fmax_mhz={}, wns_ns={}, tns_ns={:.3}, failing={}/{}, hold_wns_ns={}, hold_failing={}/{})",
            optional(self.fmax_mhz),
            optional(self.wns_ns),
            self.tns_ns,
            self.num_failing,
            self.num_endpoints,
            optional(self.hold_wns_ns),
            self.num_hold_failing,
            self.num_hold_endpoints
        )
    }

    fn __str__(&self) -> String {
        self.text.clone()
    }
}

// ---------------------------------------------------------------------------
// Back-annotation records
// ---------------------------------------------------------------------------

/// One INTERCONNECT delay from a driver pin to a load pin.
#[pyclass(name = "InterconnectDelay", get_all, frozen)]
pub struct PyInterconnectDelay {
    pub source_instance: String,
    pub source_port: String,
    pub load_instance: String,
    pub load_port: String,
    pub early_ps: DelayT,
    pub late_ps: DelayT,
}

/// One IOPATH delay; launch_edge is "posedge" or "negedge" for a clock-to-output arc.
#[pyclass(name = "IopathDelay", get_all, frozen)]
pub struct PyIopathDelay {
    pub from_port: String,
    pub to_port: String,
    pub launch_edge: Option<&'static str>,
    pub early_ps: DelayT,
    pub late_ps: DelayT,
}

/// Setup and hold limits of a data pin against a clock edge ("posedge" or "negedge").
#[pyclass(name = "TimingCheck", get_all, frozen)]
pub struct PyTimingCheck {
    pub data_port: String,
    pub clock_port: String,
    pub clock_edge: &'static str,
    pub setup_ps: DelayT,
    pub hold_ps: DelayT,
}

/// The IOPATH delays and timing checks of one cell instance.
#[pyclass(name = "CellDelays", get_all, frozen)]
pub struct PyCellDelays {
    pub instance: String,
    pub cell_type: String,
    pub iopaths: Vec<Py<PyIopathDelay>>,
    pub checks: Vec<Py<PyTimingCheck>>,
}

/// Routed delays of the top module `design`, cells and interconnect sorted by name.
#[pyclass(name = "BackAnnotation", get_all, frozen)]
pub struct PyBackAnnotation {
    pub design: String,
    pub cells: Vec<Py<PyCellDelays>>,
    pub interconnects: Vec<Py<PyInterconnectDelay>>,
}

/// One FASM feature of `tile`; `bits` is None for a set feature, else its value LSB first.
#[pyclass(name = "FasmFeature", get_all, frozen)]
pub struct PyFasmFeature {
    pub tile: String,
    pub feature: String,
    pub bits: Option<Vec<bool>>,
}

impl From<fasm::FasmFeature> for PyFasmFeature {
    fn from(feature: fasm::FasmFeature) -> Self {
        PyFasmFeature {
            tile: feature.tile,
            feature: feature.feature,
            bits: match feature.setting {
                fasm::FeatureSetting::Enabled => None,
                fasm::FeatureSetting::Bits { lsb_first } => Some(lsb_first),
            },
        }
    }
}

fn record<T>(py: Python<'_>, value: T) -> Py<T>
where
    T: pyo3::PyClass + Into<pyo3::PyClassInitializer<T>>,
{
    Py::new(py, value).expect("allocating a frozen record cannot fail")
}

fn sdf_edge(edge: ClockEdge) -> &'static str {
    match edge {
        ClockEdge::Rising => "posedge",
        ClockEdge::Falling => "negedge",
    }
}

impl From<BackAnnotation> for PyBackAnnotation {
    fn from(annotation: BackAnnotation) -> Self {
        Python::attach(|py| {
            let bounds = |delay: DelayBounds| (delay.early_ps, delay.late_ps);
            PyBackAnnotation {
                design: annotation.design,
                cells: annotation
                    .cells
                    .into_iter()
                    .map(|cell| {
                        record(
                            py,
                            PyCellDelays {
                                instance: cell.instance,
                                cell_type: cell.cell_type,
                                iopaths: cell
                                    .iopaths
                                    .into_iter()
                                    .map(|arc| {
                                        let (early_ps, late_ps) = bounds(arc.delay);
                                        record(
                                            py,
                                            PyIopathDelay {
                                                from_port: arc.from,
                                                to_port: arc.to,
                                                launch_edge: arc.launch_edge.map(sdf_edge),
                                                early_ps,
                                                late_ps,
                                            },
                                        )
                                    })
                                    .collect(),
                                checks: cell
                                    .checks
                                    .into_iter()
                                    .map(|check| {
                                        record(
                                            py,
                                            PyTimingCheck {
                                                data_port: check.data,
                                                clock_port: check.clock,
                                                clock_edge: sdf_edge(check.edge),
                                                setup_ps: check.setup_ps,
                                                hold_ps: check.hold_ps,
                                            },
                                        )
                                    })
                                    .collect(),
                            },
                        )
                    })
                    .collect(),
                interconnects: annotation
                    .interconnects
                    .into_iter()
                    .map(|net| {
                        let (early_ps, late_ps) = bounds(net.delay);
                        record(
                            py,
                            PyInterconnectDelay {
                                source_instance: net.source.instance,
                                source_port: net.source.port,
                                load_instance: net.load.instance,
                                load_port: net.load.port,
                                early_ps,
                                late_ps,
                            },
                        )
                    })
                    .collect(),
            }
        })
    }
}

// ---------------------------------------------------------------------------
// PyUtilizationReport
// ---------------------------------------------------------------------------

/// Resource utilization report.
#[pyclass(name = "UtilizationReport")]
pub struct PyUtilizationReport {
    pub(crate) rows: Vec<(String, usize, usize, f64)>,
    #[pyo3(get)]
    pub total_cells: usize,
    #[pyo3(get)]
    pub total_nets: usize,
    #[pyo3(get)]
    pub placed_cells: usize,
    #[pyo3(get)]
    pub text: String,
}

#[pymethods]
impl PyUtilizationReport {
    /// List of resource rows as (resource, used, available, percent) tuples.
    #[getter]
    fn rows(&self) -> Vec<(String, usize, usize, f64)> {
        self.rows.clone()
    }

    fn __repr__(&self) -> String {
        format!(
            "UtilizationReport(cells={}, nets={}, placed={})",
            self.total_cells, self.total_nets, self.placed_cells
        )
    }

    fn __str__(&self) -> &str {
        &self.text
    }
}
