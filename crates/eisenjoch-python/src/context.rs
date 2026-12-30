//! The `Context` class: load a chipdb and design, then pack, place, route,
//! analyse timing and write outputs on it.

use pyo3::exceptions::{PyFileNotFoundError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;

use ::eisenjoch::checkpoint;
use ::eisenjoch::chipdb::{parse_constids_inc, BelId, ChipDb};
use ::eisenjoch::common::{DelayT, PlaceStrength};
use ::eisenjoch::context::Context;
use ::eisenjoch::flow::{self, FlowError};
use ::eisenjoch::frontend::{parse_netlist, NetlistForm};
use ::eisenjoch::netlist::{CellId, NetId, Rect};
use ::eisenjoch::output::fasm;
use ::eisenjoch::output::report_json::report_json;
use ::eisenjoch::output::routed_json::{reopen, routed_json};
use ::eisenjoch::pcf;
use ::eisenjoch::placer::electro_place::{ElectroPlaceCfg, PlacerElectro};
use ::eisenjoch::placer::heap::{PlacerHeap, PlacerHeapCfg};
use ::eisenjoch::placer::land_use::{CriticalityEstimate, LandUseCfg, PlacerLandUse, TimingTerm};
use ::eisenjoch::placer::opt_trans::config::InitStrategy;
use ::eisenjoch::placer::opt_trans::{OptTransPlacerCfg, PlacerOptTrans};
use ::eisenjoch::placer::sa::{PlacerSa, PlacerSaCfg};
use ::eisenjoch::placer::{
    refine_placement, LegalizerKind, Placer, PlacerKind, PlacerPipeline, RefineCfg, RefineDelays,
};
use ::eisenjoch::router::native::{NativeRouter2, NativeRouter2Cfg};
use ::eisenjoch::router::nroute::{NRoute, NRouteCfg, TimingDrivenCfg};
use ::eisenjoch::router::raster::{RasterRouter, RasterRouterCfg};
use ::eisenjoch::router::tie_off;
use ::eisenjoch::router::{route, RouterKind};
use ::eisenjoch::sta::{
    routed_back_annotation, ClockSkewTable, CritNorm, Criticality, InterconnectModel,
    InterconnectStage, RustSta, StaSession, StaSessionError, NOTIONAL_CLASSLESS_PIPS,
};
use rustc_hash::FxHashMap;
use std::fmt::Display;
use std::path::{Path, PathBuf};

use crate::reports::{PyBackAnnotation, PyFasmFeature, PyTimingReport, PyUtilizationReport};

/// A chip database, a design netlist and their placement and routing state.
#[pyclass(name = "Context")]
pub struct PyContext {
    ctx: Context,
}

fn value_error(error: impl Display) -> PyErr {
    PyValueError::new_err(error.to_string())
}

fn runtime_error(error: impl Display) -> PyErr {
    PyRuntimeError::new_err(error.to_string())
}

/// A RuntimeError that says what went wrong, then why.
fn failure<E: Display>(what: &str) -> impl Fn(E) -> PyErr + '_ {
    move |error| PyRuntimeError::new_err(format!("{what}: {error}"))
}

fn read_netlist(path: &Path) -> PyResult<serde_json::Value> {
    let text = std::fs::read_to_string(path).map_err(|e| {
        PyFileNotFoundError::new_err(format!("Failed to read {}: {e}", path.display()))
    })?;
    NetlistForm::of(path).read(&text).map_err(|error| {
        PyRuntimeError::new_err(format!("Failed to read {}: {error:#}", path.display()))
    })
}

fn parse_choice<T>(field: &str, value: &str) -> PyResult<T>
where
    T: std::str::FromStr + strum::VariantNames,
{
    value.parse().ok().ok_or_else(|| {
        PyValueError::new_err(format!(
            "{field} {value:?} is not one of {}",
            T::VARIANTS.join(", ")
        ))
    })
}

fn choose<T: Copy>(field: &str, name: &str, choices: &[(&str, T)]) -> PyResult<T> {
    let found = choices.iter().find(|(choice, _)| *choice == name);
    found.map(|&(_, value)| value).ok_or_else(|| {
        let names: Vec<_> = choices.iter().map(|&(choice, _)| choice).collect();
        PyValueError::new_err(format!(
            "Unknown {field}: {name}. Available: {}",
            names.join(", ")
        ))
    })
}

#[derive(FromPyObject)]
struct PlaceOptions {
    placer: String,
    seed: u64,
    max_iters: Option<usize>,
    congestion_weight: f64,
    timing_weight: f64,
    init_strategy: String,
    num_threads: usize,
    legalization: String,
    timing_criticality: String,
}

#[pymethods]
impl PyContext {
    /// Create a new context from the `.bin` chip database at `chipdb`.
    /// `device` is not yet implemented.
    ///
    /// `constids` is the `constids.inc` the chipdb was built with, when not the compiled-in one.
    /// `package` names the package whose bonded pads IO may use, e.g. `ffg1156`; all pads when omitted.
    #[new]
    #[pyo3(signature = (*, chipdb=None, device=None, constids=None, package=None))]
    fn new(
        chipdb: Option<&str>,
        device: Option<&str>,
        constids: Option<&str>,
        package: Option<&str>,
    ) -> PyResult<Self> {
        let path = Path::new(match (chipdb, device) {
            (Some(path), _) => path,
            (None, Some(_)) => {
                return Err(PyValueError::new_err(
                    "Device name lookup not yet implemented, use chipdb= parameter",
                ));
            }
            (None, None) => {
                return Err(PyValueError::new_err(
                    "Either chipdb or device must be specified",
                ));
            }
        });
        let db = match constids {
            Some(constids) => {
                let text = std::fs::read_to_string(constids).map_err(|e| {
                    PyFileNotFoundError::new_err(format!("Failed to read constids {constids}: {e}"))
                })?;
                ChipDb::load_with_known_constids(path, &parse_constids_inc(&text))
            }
            None => ChipDb::load(path),
        }
        .map_err(|e| PyFileNotFoundError::new_err(format!("Failed to load chipdb: {e}")))?;

        let mut ctx = Context::new(db);
        if let Some(package) = package {
            ctx.set_package(package).map_err(value_error)?;
        }
        Ok(Self { ctx })
    }

    /// Open a design that `routed_json` or `routed_mlir` wrote, with its placement, routing and
    /// constraints. A file that ends in `.mlir` holds the `pnr` dialect.
    #[staticmethod]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "PyO3 extracts a path by value"
    )]
    fn reopen(chipdb: PathBuf, netlist: PathBuf) -> PyResult<Self> {
        let db = ChipDb::load(&chipdb)
            .map_err(|e| PyFileNotFoundError::new_err(format!("Failed to load chipdb: {e}")))?;
        let ctx = reopen(db, &read_netlist(&netlist)?).map_err(value_error)?;
        Ok(Self { ctx })
    }

    /// Load a netlist into the design: the JSON of Yosys, or the `pnr` dialect in a file that ends
    /// in `.mlir`.
    fn load_design(&mut self, path: &str) -> PyResult<()> {
        let netlist = read_netlist(Path::new(path))?;
        self.ctx.design = parse_netlist(&netlist, &self.ctx.id_pool)
            .map_err(failure("Failed to read the netlist"))?;
        Ok(())
    }

    /// Run the packer. `plugin`, a packer plugin path, is not yet implemented.
    /// `min_ii` sets the modulo schedule's initiation interval on a
    /// multi-context FABulous fabric; it must be positive.
    #[pyo3(signature = (*, plugin=None, min_ii=None))]
    fn pack(&mut self, plugin: Option<&str>, min_ii: Option<u32>) -> PyResult<()> {
        if plugin.is_some() {
            return Err(PyRuntimeError::new_err(
                "Plugin loading not yet implemented",
            ));
        }
        let min_ii = min_ii
            .map(|ii| {
                std::num::NonZeroU32::new(ii)
                    .ok_or_else(|| PyValueError::new_err("min_ii must be positive, got 0"))
            })
            .transpose()?;
        let options = ::eisenjoch::packer::PackOptions { min_ii };
        ::eisenjoch::packer::pack_default_with(&mut self.ctx, &options)
            .map_err(failure("Packer error"))
    }

    /// Add a region of [x0, y0, x1, y1] tile rectangles and return its index.
    fn add_region(&mut self, name: &str, rects: Vec<[i32; 4]>) -> u32 {
        let idx = self.ctx.design.add_region(self.ctx.id_pool.intern(name));
        let rects = rects.into_iter();
        self.ctx.design.region_mut(idx).rects = rects
            .map(|[x0, y0, x1, y1]| Rect::new(x0, y0, x1, y1))
            .collect();
        idx
    }

    /// Constrain a cell to a region index returned by add_region.
    fn constrain_cell_to_region(&mut self, cell: &str, region: u32) -> PyResult<()> {
        let cell_idx = self
            .ctx
            .design
            .cell_by_name(self.ctx.id_pool.intern(cell))
            .ok_or_else(|| PyValueError::new_err(format!("Cell not found: {cell}")))?;
        self.ctx.design.cell_edit(cell_idx).set_region(Some(region));
        Ok(())
    }

    fn constrain_cells_to_region(&mut self, cells: Vec<String>, region: u32) -> PyResult<()> {
        cells
            .into_iter()
            .try_for_each(|cell| self.constrain_cell_to_region(&cell, region))
    }

    /// Save a checkpoint of current placement/routing state.
    fn save_checkpoint(&self, path: &str) -> PyResult<()> {
        checkpoint::save(&self.ctx, Path::new(path)).map_err(failure("Save checkpoint error"))
    }

    /// Load a checkpoint. Restored cells are Fixed, so later place()/route() calls
    /// only handle new or changed cells and nets.
    fn load_checkpoint(&mut self, path: &str) -> PyResult<()> {
        let cp = checkpoint::Checkpoint::load_from_file(Path::new(path))
            .map_err(failure("Load checkpoint error"))?;
        checkpoint::restore(&mut self.ctx, &cp);
        Ok(())
    }

    /// Place cells of `cell_type` on BELs of `bel_type`, for netlists whose cell types
    /// differ from the chipdb's BEL types.
    fn add_cell_type_alias(&mut self, cell_type: &str, bel_type: &str) {
        self.ctx.add_cell_type_alias(cell_type, bel_type);
    }

    /// Lock a cell before placement to BEL `bel_name` (e.g. "IO0", "L0_LUT") of tile (x, y).
    fn place_cell(&mut self, cell: &str, x: i32, y: i32, bel_name: &str) -> PyResult<()> {
        let cell_idx = self
            .ctx
            .design
            .cell_by_name(self.ctx.id_pool.intern(cell))
            .ok_or_else(|| PyValueError::new_err(format!("Cell '{cell}' not found")))?;

        let chipdb = self.ctx.chipdb();
        let tile = chipdb.tile_by_xy(x, y);
        let bels = chipdb.tile_type(tile).bels.get();
        let bel_idx = bels
            .iter()
            .position(|bel| chipdb.constid_str(bel.name) == Some(bel_name))
            .ok_or_else(|| {
                PyValueError::new_err(format!("BEL '{bel_name}' not found in tile ({x}, {y})"))
            })?;

        let bel = BelId::new(tile, bel_idx as i32);
        if !self.ctx.bind_bel(bel, cell_idx, PlaceStrength::Locked) {
            return Err(PyRuntimeError::new_err(format!(
                "Failed to bind cell '{cell}' to BEL '{bel_name}' at ({x}, {y})"
            )));
        }
        Ok(())
    }

    /// Run the placer that `options.placer` names on the design.
    ///
    /// Args:
    ///     options: An `eisenjoch.PlaceOptions`. Raises ValueError for an unknown placer,
    ///         init_strategy or legalization and RuntimeError when the placer fails.
    fn place(&mut self, options: PlaceOptions) -> PyResult<()> {
        let PlaceOptions {
            placer,
            seed,
            max_iters,
            congestion_weight,
            timing_weight,
            init_strategy,
            num_threads,
            legalization,
            timing_criticality,
        } = options;
        match parse_choice::<PlacerKind>("placer", &placer)? {
            PlacerKind::Heap => {
                let cfg = PlacerHeapCfg {
                    seed,
                    congestion_weight,
                    ..PlacerHeapCfg::default()
                };
                PlacerHeap
                    .place(&mut self.ctx, &cfg)
                    .map_err(failure("HeAP placer error"))
            }
            PlacerKind::Sa => {
                let cfg = PlacerSaCfg {
                    seed,
                    congestion_weight,
                    ..PlacerSaCfg::default()
                };
                PlacerSa
                    .place(&mut self.ctx, &cfg)
                    .map_err(failure("SA placer error"))
            }
            PlacerKind::OptTrans => {
                let init_strategy = parse_choice::<InitStrategy>("init_strategy", &init_strategy)?;
                let legalization = parse_choice::<LegalizerKind>("legalization", &legalization)?;
                let mut cfg = OptTransPlacerCfg {
                    seed,
                    timing_weight,
                    num_threads: num_threads.max(1),
                    init_strategy,
                    legalization,
                    ..OptTransPlacerCfg::default()
                };
                if cfg.timing_weight > 0.0 {
                    cfg.timing_criticality =
                        ideal_net_criticality(&self.ctx).map_err(failure(STA_FAILURE))?;
                }
                if let Some(iters) = max_iters {
                    cfg.max_outer_iters = iters;
                }
                PlacerOptTrans
                    .place(&mut self.ctx, &cfg)
                    .map_err(failure("OptTrans placer error"))
            }
            PlacerKind::LandUse => {
                let estimate = choose(
                    "timing_criticality",
                    &timing_criticality,
                    &[
                        ("ideal", CriticalityEstimate::Ideal),
                        ("zone_placed", CriticalityEstimate::ZonePlaced),
                    ],
                )?;
                let cfg = LandUseCfg {
                    seed,
                    legalization: parse_choice::<LegalizerKind>("legalization", &legalization)?,
                    num_threads,
                    timing: (timing_weight > 0.0).then(|| TimingTerm::new(estimate, timing_weight)),
                    ..LandUseCfg::default()
                };
                PlacerLandUse
                    .place(&mut self.ctx, &cfg)
                    .map_err(failure("Land-use placer error"))
            }
            PlacerKind::Electro => {
                let mut cfg = ElectroPlaceCfg {
                    seed,
                    ..ElectroPlaceCfg::default()
                };
                if let Some(iters) = max_iters {
                    cfg.max_iters = iters;
                }
                PlacerElectro
                    .place(&mut self.ctx, &cfg)
                    .map_err(failure("ElectroPlace error"))
            }
        }
    }

    /// Run placer1 refinement on a legal placement; raises RuntimeError if it fails or leaves it illegal.
    /// `timing_driven` weights moves by RustSTA criticality on placed-wire estimates.
    /// `crit_norm`: "required_time" (1 - s/D_req) or "wns_relaxed" (required times shifted by a failing WNS).
    /// `delay_model`: "exact_search" (pip-graph shortest path) or "predicted" (Manhattan, as upstream).
    /// `tail_gain`: stop once the accept rate collapses and an iteration gains under this wirelength fraction; None keeps upstream's rule.
    #[pyo3(signature = (*, timing_driven, crit_norm, delay_model, tail_gain=None))]
    fn refine(
        &mut self,
        timing_driven: bool,
        crit_norm: &str,
        delay_model: &str,
        tail_gain: Option<f64>,
    ) -> PyResult<()> {
        if let Some(gain) = tail_gain.filter(|gain| !(0.0..1.0).contains(gain)) {
            return Err(PyValueError::new_err(format!(
                "tail_gain {gain} is outside [0, 1). Pass a wirelength fraction such as 0.0005, or None for upstream's stop rule."
            )));
        }
        let delays = choose(
            "delay_model",
            delay_model,
            &[
                ("exact_search", RefineDelays::ExactSearch),
                ("predicted", RefineDelays::Predicted),
            ],
        )?;
        let crit_norm = choose(
            "crit_norm",
            crit_norm,
            &[
                ("required_time", CritNorm::RequiredTime),
                ("wns_relaxed", CritNorm::WnsRelaxed),
            ],
        )?;
        let cfg = RefineCfg {
            timing_driven,
            crit_norm,
            delays,
            tail_gain,
            ..RefineCfg::default()
        };
        refine_placement(&mut self.ctx, &cfg)
            .and_then(|_| PlacerPipeline::validate(&self.ctx))
            .map_err(failure("Refine placer error"))
    }

    /// Fix setup violations with moves and replicas, then large hold violations with LUT1 buffers.
    /// Then move cells again by trial routes of the critical connections.
    ///
    /// Call it between placement and routing. Returns a one-line summary.
    fn phys_opt(&mut self) -> PyResult<String> {
        flow::phys_opt(&mut self.ctx)
            .map(|stats| stats.to_string())
            .map_err(runtime_error)
    }

    /// Route every unrouted connection with router "nroute", "raster", "corridor" or "native-router2". A failure leaves the routes as they were.
    ///
    /// `bb_margin` bounds A* in tiles, default 3; `max_iterations` defaults to 50 for nroute. `skip_unplaced` skips nets with an unplaced driver.
    /// `timing_driven` weights each connection's delay by its STA criticality (nroute only).
    /// `native_binary` is the Python-enabled nextpnr-generic that native-router2 runs, and `seed` its seed.
    #[pyo3(signature = (*, router="nroute", bb_margin=None, max_iterations=None, skip_unplaced=false, timing_driven=false, native_binary=None, seed=1))]
    #[expect(
        clippy::too_many_arguments,
        reason = "each is a Python keyword argument"
    )]
    fn route(
        &mut self,
        router: &str,
        bb_margin: Option<i32>,
        max_iterations: Option<usize>,
        skip_unplaced: bool,
        timing_driven: bool,
        native_binary: Option<&str>,
        seed: u64,
    ) -> PyResult<()> {
        let router = parse_choice::<RouterKind>("router", router)?;
        if timing_driven && router != RouterKind::NRoute {
            return Err(PyValueError::new_err(format!(
                "Router {} is not timing-driven; only nroute is",
                <&str>::from(router)
            )));
        }
        ::eisenjoch::context::fixup_lut_pairs(&mut self.ctx);
        let nets = routable_nets(&self.ctx, skip_unplaced);
        match router {
            RouterKind::NativeRouter2 => {
                let binary = native_binary.ok_or_else(|| {
                    PyValueError::new_err("native-router2 requires native_binary")
                })?;
                if bb_margin.is_some() || max_iterations.is_some() {
                    return Err(PyValueError::new_err(
                        "native-router2 uses upstream router settings; drop bb_margin and max_iterations",
                    ));
                }
                let cfg = NativeRouter2Cfg {
                    binary: binary.into(),
                    seed,
                };
                route(&mut self.ctx, &NativeRouter2, &cfg, &nets)
                    .map_err(failure("Native router2 error"))
            }
            RouterKind::NRoute => {
                let mut cfg = NRouteCfg {
                    timing: timing_driven.then(TimingDrivenCfg::default),
                    ..NRouteCfg::default()
                };
                if let Some(margin) = bb_margin {
                    cfg.bb_margin = margin;
                }
                if let Some(iters) = max_iterations {
                    cfg.max_iterations = iters;
                }
                route(&mut self.ctx, &NRoute, &cfg, &nets).map_err(failure("nRoute error"))
            }
            RouterKind::Raster | RouterKind::Corridor => {
                let mut cfg = if router == RouterKind::Corridor {
                    RasterRouterCfg {
                        use_corridor: true,
                        max_iterations: 1,
                        ..RasterRouterCfg::default()
                    }
                } else {
                    RasterRouterCfg {
                        verbose: true,
                        ..RasterRouterCfg::default()
                    }
                };
                if let Some(iters) = max_iterations {
                    cfg.max_iterations = iters;
                }
                route(&mut self.ctx, &RasterRouter, &cfg, &nets)
                    .map_err(failure("RasterRouter error"))
            }
        }
    }

    /// Refine routing delay on a fully routed combinational LUT6/IOB design.
    /// Returns modeled critical-path delays in ps, starting with the input route.
    fn refine_routed_timing(&mut self, passes: usize) -> PyResult<Vec<i64>> {
        ::eisenjoch::router::timing_refine::refine(&mut self.ctx, passes)
            .map(|reports| {
                reports
                    .into_iter()
                    .map(eisenjoch::router::timing_refine::TimingPass::total_ps)
                    .collect()
            })
            .map_err(|e| PyRuntimeError::new_err(format!("Route timing refinement error: {e:#}")))
    }

    /// Constrain a clock net to `freq_mhz`; raises ValueError for an unknown net.
    #[pyo3(signature = (net_name, *, freq_mhz))]
    fn add_clock(&mut self, net_name: &str, freq_mhz: f64) -> PyResult<()> {
        let period_ps = clock_period_ps(freq_mhz)?;
        let net = self
            .ctx
            .design
            .net_by_name(self.ctx.id_pool.intern(net_name))
            .ok_or_else(|| PyValueError::new_err(format!("Unknown clock net: {net_name}")))?;
        self.ctx
            .design
            .net_edit(net)
            .set_clock_constraint(period_ps);
        Ok(())
    }

    /// Constrain every unconstrained register clock net to `freq_mhz`; returns all register clock nets.
    #[pyo3(signature = (*, freq_mhz))]
    fn constrain_clocks(&mut self, freq_mhz: f64) -> PyResult<Vec<String>> {
        flow::constrain_clocks(&mut self.ctx, freq_mhz).map_err(|e| match e {
            FlowError::Timing(e) => failure(STA_FAILURE)(e),
            e => value_error(e),
        })
    }

    /// Apply FABulous PCF commands to the unpacked design; returns one log line per command.
    ///
    /// Raises ValueError on a malformed command or one naming something the design or chipdb
    /// lacks. Commands before the failing one stay applied.
    #[pyo3(signature = (*, pcf))]
    fn apply_pcf(&mut self, pcf: &str) -> PyResult<Vec<String>> {
        let commands = pcf::parse(pcf).map_err(value_error)?;
        let applied = pcf::apply(&mut self.ctx, &commands).map_err(value_error)?;
        Ok(applied.iter().map(ToString::to_string).collect())
    }

    /// Time routing and timing reports with a clock skew table in the JSON format of
    /// `chip_database/measure_clock_skew.py`.
    ///
    /// Raises ValueError when the table is malformed or is for another part than the chipdb.
    #[pyo3(signature = (*, table))]
    fn set_clock_skew(&mut self, table: &str) -> PyResult<()> {
        ClockSkewTable::from_json(table)
            .and_then(|table| self.ctx.set_clock_skew(table))
            .map_err(value_error)
    }

    /// Append SDC commands (times in ns) and check them against the current netlist.
    ///
    /// Raises ValueError, leaving the constraints unchanged, when RustSTA rejects the text.
    #[pyo3(signature = (*, sdc))]
    fn apply_sdc(&mut self, sdc: &str) -> PyResult<()> {
        let accepted = self.ctx.design.sdc.len();
        self.ctx.design.sdc.push_str(sdc);
        self.ctx.design.sdc.push('\n');
        RustSta::build(&self.ctx).map(|_| ()).map_err(|e| {
            self.ctx.design.sdc.truncate(accepted);
            PyValueError::new_err(format!("Timing constraints rejected: {e}"))
        })
    }

    /// Run static timing analysis and return a report.
    ///
    /// Args:
    ///     stage: Interconnect delay source, "placed" (estimate) or "routed" (pip delays).
    ///     paths_per_domain: Worst paths kept per clock domain pair. Default 1.
    #[pyo3(signature = (*, stage, paths_per_domain=1))]
    fn timing_report(&self, stage: &str, paths_per_domain: usize) -> PyResult<PyTimingReport> {
        let stage = choose(
            "timing stage",
            stage,
            &[
                ("placed", InterconnectStage::Placed),
                ("routed", InterconnectStage::Routed),
            ],
        )?;
        let model = interconnect_model(&self.ctx).map_err(failure(STA_FAILURE))?;
        let session = StaSession::build(&self.ctx, model, stage)
            .and_then(|session| session.with_clock_skew(&self.ctx))
            .map_err(failure(STA_FAILURE))?;
        let report = session
            .report(&self.ctx, paths_per_domain)
            .map_err(failure(STA_FAILURE))?;
        Ok(PyTimingReport {
            fmax_mhz: report.fmax_mhz(),
            wns_ns: report.wns_ns(),
            tns_ns: report.tns_ns(),
            num_failing: report.failing_endpoints(),
            num_endpoints: report.endpoints(),
            hold_wns_ns: report.hold_wns_ns(),
            hold_tns_ns: report.hold_tns_ns(),
            num_hold_failing: report.hold_failing_endpoints(),
            num_hold_endpoints: report.hold_endpoints(),
            num_unclocked: report.unchecked.unclocked,
            num_no_launch: report.unchecked.no_launch,
            num_no_capture: report.unchecked.no_capture,
            nextpnr_json: serde_json::to_string_pretty(&report_json(&self.ctx, &report))
                .expect("a JSON value serialises"),
            text: report.to_string(),
        })
    }

    /// Routed cell and interconnect delays in ps, for writing an SDF file.
    ///
    /// Raises RuntimeError when a net is not fully routed or the chipdb has no speed grade.
    fn routed_back_annotation(&self, py: Python<'_>) -> PyResult<PyBackAnnotation> {
        let model = interconnect_model(&self.ctx).map_err(failure(STA_FAILURE))?;
        routed_back_annotation(&self.ctx, &model)
            .map(|annotation| PyBackAnnotation::new(py, annotation))
            .map_err(failure(STA_FAILURE))
    }

    /// Raise RuntimeError when the chip database has no FASM names, which `fasm_text` needs.
    fn require_fasm_names(&self) -> PyResult<()> {
        fasm::fasm_section(&self.ctx)
            .map(|_| ())
            .map_err(runtime_error)
    }

    /// FASM features of the routed design, named by the FASM section of the chip database.
    ///
    /// Raises RuntimeError when the section does not name what the design uses, a cell is unplaced
    /// or a parameter has no exact bits.
    fn fasm_features(&self) -> PyResult<Vec<PyFasmFeature>> {
        fasm::fasm_features(&self.ctx)
            .map(|features| features.into_iter().map(PyFasmFeature::from).collect())
            .map_err(runtime_error)
    }

    /// The routed design as FASM text, one feature per line.
    ///
    /// Raises RuntimeError for the same reasons as `fasm_features`.
    fn fasm_text(&self) -> PyResult<String> {
        fasm::fasm_text(&self.ctx).map_err(runtime_error)
    }

    /// `fasm_text` with the producer, part and design, the site of each cell and the net of each
    /// routed feature as annotations. `fasmpp lift` reads them.
    ///
    /// `part` may be left out for a chip database of one part. Raises RuntimeError for the same
    /// reasons as `fasm_features`, or when the part is not clear or a cell has no site.
    #[pyo3(signature = (part = None))]
    fn annotated_fasm_text(&self, part: Option<&str>) -> PyResult<String> {
        fasm::annotated_fasm_text(&self.ctx, part).map_err(runtime_error)
    }

    /// The part of the chip database that `part` names, or its only part.
    ///
    /// Raises RuntimeError when the chip database does not serve `part`, or serves several parts
    /// and `part` is None.
    #[pyo3(signature = (part = None))]
    fn fasm_part(&self, part: Option<&str>) -> PyResult<&str> {
        fasm::design_part(&self.ctx, part).map_err(runtime_error)
    }

    /// Route constant net `net` onto one of `wires` (named `tile/wire`) through free wires.
    ///
    /// Returns the first name in `wires` for the node it reached. Raises ValueError for an
    /// unknown net or wire name, RuntimeError when `net` is not constant or no free chain
    /// from a constant wire reaches any of `wires`.
    #[pyo3(signature = (net, *, wires))]
    fn tie_off(&mut self, net: &str, mut wires: Vec<String>) -> PyResult<String> {
        let net_id = self
            .ctx
            .design
            .net_by_name(self.ctx.id_pool.intern(net))
            .ok_or_else(|| PyValueError::new_err(format!("Unknown net: {net}")))?;
        let chipdb = self.ctx.chipdb();
        let candidates = wires
            .iter()
            .map(|name| chipdb.wire_by_name(name))
            .collect::<Result<Vec<_>, _>>()
            .map_err(value_error)?;
        let tied = tie_off::tie_off(&mut self.ctx, net_id, &candidates)
            .map_err(failure(&format!("Tie-off of {net}")))?;
        let index = candidates
            .iter()
            .position(|&wire| wire == tied)
            .expect("tie_off returns one of its candidates");
        Ok(wires.swap_remove(index))
    }

    /// Set each of `features` on BEL `bel` (named `tile/bel`) through a placeholder cell of its type.
    ///
    /// Returns False, adding nothing, when a cell already holds `bel`. Raises ValueError for an
    /// unknown BEL name.
    #[pyo3(signature = (bel, *, features))]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "PyO3 extracts a list by value"
    )]
    fn configure_unused_bel(&mut self, bel: &str, features: Vec<String>) -> PyResult<bool> {
        let bel_id = self.ctx.chipdb().bel_by_name(bel).map_err(value_error)?;
        let features: Vec<&str> = features.iter().map(String::as_str).collect();
        Ok(tie_off::configure_unused_bel(&mut self.ctx, bel_id, &features).is_some())
    }

    /// The routed design as nextpnr `write_json` text, with NEXTPNR_BEL on cells and ROUTING on nets.
    ///
    /// Raises RuntimeError when a property is an integer wider than 32 bits.
    fn routed_json(&self) -> PyResult<String> {
        let json = routed_json(&self.ctx).map_err(runtime_error)?;
        Ok(serde_json::to_string_pretty(&json).expect("a JSON value serialises"))
    }

    /// The routed design as text of the `pnr` dialect of MLIR.
    fn routed_mlir(&self) -> PyResult<String> {
        let json = routed_json(&self.ctx).map_err(runtime_error)?;
        NetlistForm::Mlir.write(&json).map_err(runtime_error)
    }

    /// Per-resource-type utilization report.
    fn utilization_report(&self) -> PyUtilizationReport {
        let report = self.ctx.utilization_report();
        let rows = report
            .rows
            .iter()
            .map(|r| (r.resource.clone(), r.used, r.available, r.percent()))
            .collect();
        PyUtilizationReport {
            rows,
            total_cells: report.total_cells,
            total_nets: report.total_nets,
            placed_cells: report.placed_cells,
            text: report.to_string(),
        }
    }

    /// Placement density over `window` x `window` tile regions.
    ///
    /// Returns a dict: max_density and avg_density (0.0-1.0), hotspot (top-left tile of
    /// the densest region), hot_regions (count above 50%) and grid ((x, y, density) of those).
    #[pyo3(signature = (window=10))]
    fn placement_density<'py>(
        &self,
        py: Python<'py>,
        window: i32,
    ) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
        let report = self.ctx.placement_density(window);
        let dict = pyo3::types::PyDict::new(py);
        dict.set_item("max_density", report.max_density)?;
        dict.set_item("avg_density", report.avg_density)?;
        dict.set_item("hotspot", report.hotspot)?;
        dict.set_item("hot_regions", report.hot_regions)?;
        dict.set_item("grid", report.grid)?;
        Ok(dict)
    }

    /// Estimate routing congestion.
    ///
    /// Returns a dict with max_congestion, avg_congestion, hotspot, hotspot_axis,
    /// and hot_edges above the given threshold.
    #[pyo3(signature = (threshold=0.5))]
    fn congestion_estimate<'py>(
        &self,
        py: Python<'py>,
        threshold: f64,
    ) -> PyResult<Bound<'py, pyo3::types::PyDict>> {
        let report = self.ctx.estimate_congestion(threshold);
        let dict = pyo3::types::PyDict::new(py);
        dict.set_item("max_congestion", report.max_congestion)?;
        dict.set_item("avg_congestion", report.avg_congestion)?;
        dict.set_item("hotspot", report.hotspot)?;
        dict.set_item("hotspot_axis", format!("{:?}", report.hotspot_axis))?;
        let hot_edges: Vec<(i32, i32, String, f64)> = report
            .hot_edges
            .iter()
            .map(|(x, y, axis, c)| (*x, *y, format!("{axis:?}"), *c))
            .collect();
        dict.set_item("hot_edges", hot_edges)?;
        Ok(dict)
    }

    fn total_hpwl(&self) -> f64 {
        ::eisenjoch::metrics::total_hpwl(&self.ctx)
    }

    /// HPWL lower bound: each net's bbox over its locked (IO-fixed) cells only.
    fn total_hpwl_locked_only(&self) -> f64 {
        ::eisenjoch::metrics::total_hpwl_locked_only(&self.ctx)
    }

    /// Total Bresenham line estimate wirelength (tighter than HPWL).
    fn total_line_estimate(&self) -> f64 {
        ::eisenjoch::metrics::total_line_estimate(&self.ctx)
    }

    /// Total congestion cost: Σ (demand/capacity)² across all tile edges.
    fn total_congestion_cost(&self) -> f64 {
        ::eisenjoch::metrics::total_congestion_cost(&self.ctx)
    }

    /// Total routed wirelength (wire count). Only meaningful after routing.
    fn total_routed_wirelength(&self) -> usize {
        ::eisenjoch::metrics::total_routed_wirelength(&self.ctx)
    }

    /// Grid width in tiles.
    #[getter]
    fn width(&self) -> i32 {
        self.ctx.chipdb().width()
    }

    /// Grid height in tiles.
    #[getter]
    fn height(&self) -> i32 {
        self.ctx.chipdb().height()
    }

    /// List of all cell names in the design.
    #[getter]
    fn cells(&self) -> Vec<String> {
        self.ctx
            .cells()
            .filter(eisenjoch::context::Cell::is_alive)
            .map(|c| c.name().to_owned())
            .collect()
    }

    /// List of all net names in the design.
    #[getter]
    fn nets(&self) -> Vec<String> {
        self.ctx
            .nets()
            .filter(eisenjoch::context::Net::is_alive)
            .map(|n| n.name().to_owned())
            .collect()
    }

    fn __repr__(&self) -> String {
        format!(
            "Context(width={}, height={}, cells={}, nets={})",
            self.ctx.chipdb().width(),
            self.ctx.chipdb().height(),
            self.ctx.design.num_cells(),
            self.ctx.design.num_nets()
        )
    }
}

const PS_PER_US: f64 = 1_000_000.0;

fn clock_period_ps(freq_mhz: f64) -> PyResult<DelayT> {
    if !(freq_mhz.is_finite() && freq_mhz > 0.0) {
        return Err(PyValueError::new_err(format!(
            "Clock frequency must be positive and finite, got {freq_mhz} MHz"
        )));
    }
    Ok((PS_PER_US / freq_mhz).round() as DelayT)
}

fn routable_nets(ctx: &Context, skip_unplaced: bool) -> Vec<NetId> {
    let nets = ::eisenjoch::router::net::collect_routable_nets(ctx);
    if !skip_unplaced {
        return nets;
    }
    nets.into_iter()
        .filter(|&net_idx| {
            let net = ctx.net(net_idx);
            net.driver_cell_port()
                .is_none_or(|dp| is_routable_endpoint(ctx, dp.cell))
                && net
                    .users()
                    .iter()
                    .all(|user| !user.is_valid() || is_routable_endpoint(ctx, user.cell))
        })
        .collect()
}

fn is_routable_endpoint(ctx: &Context, cell_idx: CellId) -> bool {
    if ctx.cell_loc(cell_idx).is_none() {
        return false;
    }
    let name = ctx.name_of(ctx.cell(cell_idx).name_id());
    !name.starts_with("$io$") && !name.starts_with("$PACKER_")
}

const STA_FAILURE: &str = "Timing analysis error";

fn interconnect_model(ctx: &Context) -> Result<InterconnectModel, StaSessionError> {
    InterconnectModel::new(ctx, NOTIONAL_CLASSLESS_PIPS).map_err(StaSessionError::from)
}

fn ideal_net_criticality(ctx: &Context) -> Result<FxHashMap<NetId, f32>, StaSessionError> {
    let session = StaSession::build_ideal(ctx, interconnect_model(ctx)?)?;
    ctx.design
        .iter_alive_nets()
        .map(|(net, _)| {
            let criticality = session
                .net_sinks(net)?
                .iter()
                .filter_map(|sink| sink.criticality())
                .map(Criticality::value)
                .fold(0.0, f64::max);
            Ok((net, criticality as f32))
        })
        .collect()
}
