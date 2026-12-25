//! The `Context` class: load a chipdb and design, then pack, place, route,
//! analyse timing and write outputs on it.

use pyo3::exceptions::{PyFileNotFoundError, PyRuntimeError, PyValueError};
use pyo3::prelude::*;

use ::eisenjoch::checkpoint;
use ::eisenjoch::chipdb::ChipDb;
use ::eisenjoch::common::DelayT;
use ::eisenjoch::context::Context;
use ::eisenjoch::flow::{self, FlowError};
use ::eisenjoch::frontend::parse_json;
use ::eisenjoch::netlist::{CellId, NetId, Rect};
use ::eisenjoch::output::fasm;
use ::eisenjoch::output::report_json::report_json;
use ::eisenjoch::output::routed_json::routed_json;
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
use ::eisenjoch::router::RouterKind;
use ::eisenjoch::sta::{
    routed_back_annotation, ClockSkewTable, CritNorm, Criticality, InterconnectModel,
    InterconnectStage, PlacedEstimate, RustSta, StaSession, StaSessionError,
    NOTIONAL_CLASSLESS_PIPS,
};
use rustc_hash::FxHashMap;
use std::path::Path;

use crate::reports::{PyBackAnnotation, PyFasmFeature, PyTimingReport, PyUtilizationReport};

/// A chip database, a design netlist and their placement and routing state.
#[pyclass(name = "Context")]
pub struct PyContext {
    ctx: Context,
}

fn parse_choice<T>(field: &str, value: &str) -> PyResult<T>
where
    T: std::str::FromStr + strum::VariantNames,
{
    value.parse().map_err(|_| {
        PyValueError::new_err(format!(
            "{field} {value:?} is not one of {}",
            T::VARIANTS.join(", ")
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
    ///
    /// Args:
    ///     device: Device name (not yet implemented).
    ///     constids: `constids.inc` the chipdb was built with, when not the compiled-in one.
    ///     package: Package whose bonded pads IO may use, e.g. `ffg1156`; all pads when omitted.
    #[new]
    #[pyo3(signature = (*, chipdb=None, device=None, constids=None, package=None))]
    fn new(
        chipdb: Option<&str>,
        device: Option<&str>,
        constids: Option<&str>,
        package: Option<&str>,
    ) -> PyResult<Self> {
        let chipdb_path = match (chipdb, device) {
            (Some(path), _) => path.to_owned(),
            (None, Some(_dev)) => {
                return Err(PyValueError::new_err(
                    "Device name lookup not yet implemented, use chipdb= parameter",
                ));
            }
            (None, None) => {
                return Err(PyValueError::new_err(
                    "Either chipdb or device must be specified",
                ));
            }
        };

        let db = match constids {
            Some(path) => {
                let text = std::fs::read_to_string(path).map_err(|e| {
                    PyFileNotFoundError::new_err(format!("Failed to read constids {path}: {e}"))
                })?;
                ChipDb::load_with_known_constids(
                    Path::new(&chipdb_path),
                    &::eisenjoch::chipdb::parse_constids_inc(&text),
                )
            }
            None => ChipDb::load(Path::new(&chipdb_path)),
        }
        .map_err(|e| PyFileNotFoundError::new_err(format!("Failed to load chipdb: {e}")))?;

        let mut ctx = Context::new(db);
        if let Some(package) = package {
            ctx.set_package(package)
                .map_err(|e| PyValueError::new_err(e.to_string()))?;
        }
        Ok(Self { ctx })
    }

    /// Load a Yosys JSON netlist into the design.
    fn load_design(&mut self, path: &str) -> PyResult<()> {
        let json_str = std::fs::read_to_string(path)
            .map_err(|e| PyFileNotFoundError::new_err(format!("Failed to read {path}: {e}")))?;
        let design = parse_json(&json_str, &self.ctx.id_pool)
            .map_err(|e| PyRuntimeError::new_err(format!("Failed to parse JSON: {e}")))?;
        self.ctx.design = design;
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
            .map_err(|e| PyRuntimeError::new_err(format!("Packer error: {e}")))
    }

    /// Add a region of [x0, y0, x1, y1] tile rectangles and return its index.
    fn add_region(&mut self, name: &str, rects: Vec<[i32; 4]>) -> PyResult<u32> {
        let id = self.ctx.id_pool.intern(name);
        let idx = self.ctx.design.add_region(id);
        let region = self.ctx.design.region_mut(idx);
        for r in rects {
            region.rects.push(Rect::new(r[0], r[1], r[2], r[3]));
        }
        Ok(idx)
    }

    /// Constrain a cell to a region index returned by add_region.
    fn constrain_cell_to_region(&mut self, cell: &str, region: u32) -> PyResult<()> {
        let cell_id = self.ctx.id_pool.intern(cell);
        let cell_idx = self
            .ctx
            .design
            .cell_by_name(cell_id)
            .ok_or_else(|| PyValueError::new_err(format!("Cell not found: {cell}")))?;
        self.ctx.design.cell_edit(cell_idx).set_region(Some(region));
        Ok(())
    }

    fn constrain_cells_to_region(&mut self, cells: Vec<String>, region: u32) -> PyResult<()> {
        for cell in &cells {
            self.constrain_cell_to_region(cell, region)?;
        }
        Ok(())
    }

    /// Save a checkpoint of current placement/routing state.
    fn save_checkpoint(&self, path: &str) -> PyResult<()> {
        checkpoint::save(&self.ctx, Path::new(path))
            .map_err(|e| PyRuntimeError::new_err(format!("Save checkpoint error: {e}")))
    }

    /// Load a checkpoint. Restored cells are Fixed, so later place()/route() calls
    /// only handle new or changed cells and nets.
    fn load_checkpoint(&mut self, path: &str) -> PyResult<()> {
        let cp = checkpoint::Checkpoint::load_from_file(Path::new(path))
            .map_err(|e| PyRuntimeError::new_err(format!("Load checkpoint error: {e}")))?;
        checkpoint::restore(&mut self.ctx, &cp)
            .map_err(|e| PyRuntimeError::new_err(format!("Restore error: {e}")))?;
        Ok(())
    }

    /// Place cells of `cell_type` on BELs of `bel_type`, for netlists whose cell types
    /// differ from the chipdb's BEL types.
    fn add_cell_type_alias(&mut self, cell_type: &str, bel_type: &str) {
        self.ctx.add_cell_type_alias(cell_type, bel_type);
    }

    /// Lock a cell before placement to BEL `bel_name` (e.g. "IO0", "L0_LUT") of tile (x, y).
    fn place_cell(&mut self, cell: &str, x: i32, y: i32, bel_name: &str) -> PyResult<()> {
        use ::eisenjoch::chipdb::BelId;
        use ::eisenjoch::common::PlaceStrength;

        let cell_id = self.ctx.id_pool.intern(cell);
        let cell_idx = self
            .ctx
            .design
            .cell_by_name(cell_id)
            .ok_or_else(|| PyValueError::new_err(format!("Cell '{cell}' not found")))?;

        let tile = self.ctx.chipdb().tile_by_xy(x, y);
        let chipdb = self.ctx.chipdb();
        let tt = chipdb.tile_type(tile);
        let bel_idx = tt
            .bels
            .get()
            .iter()
            .position(|b| {
                let n: i32 = unsafe { ::eisenjoch::read_packed!(*b, name) };
                chipdb.constid_str(n) == Some(bel_name)
            })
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
                    .map_err(|e| PyRuntimeError::new_err(format!("HeAP placer error: {e}")))
            }
            PlacerKind::Sa => {
                let cfg = PlacerSaCfg {
                    seed,
                    congestion_weight,
                    ..PlacerSaCfg::default()
                };
                PlacerSa
                    .place(&mut self.ctx, &cfg)
                    .map_err(|e| PyRuntimeError::new_err(format!("SA placer error: {e}")))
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
                    cfg.timing_criticality = ideal_net_criticality(&self.ctx).map_err(sta_error)?;
                }
                if let Some(iters) = max_iters {
                    cfg.max_outer_iters = iters;
                }
                PlacerOptTrans
                    .place(&mut self.ctx, &cfg)
                    .map_err(|e| PyRuntimeError::new_err(format!("OptTrans placer error: {e}")))
            }
            PlacerKind::LandUse => {
                let estimate = match timing_criticality.as_str() {
                    "ideal" => CriticalityEstimate::Ideal,
                    "zone_placed" => CriticalityEstimate::ZonePlaced,
                    other => {
                        return Err(PyValueError::new_err(format!(
                            "Unknown timing_criticality: {other}. Available: ideal, zone_placed"
                        )))
                    }
                };
                let cfg = LandUseCfg {
                    seed,
                    legalization: parse_choice::<LegalizerKind>("legalization", &legalization)?,
                    num_threads,
                    timing: (timing_weight > 0.0).then(|| TimingTerm::new(estimate, timing_weight)),
                    ..LandUseCfg::default()
                };
                PlacerLandUse
                    .place(&mut self.ctx, &cfg)
                    .map_err(|e| PyRuntimeError::new_err(format!("Land-use placer error: {e}")))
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
                    .map_err(|e| PyRuntimeError::new_err(format!("ElectroPlace error: {e}")))
            }
        }
    }

    /// Run placer1 refinement on a legal placement; raises RuntimeError if it fails or leaves it illegal.
    ///
    /// Args:
    ///     timing_driven: Weight moves by RustSTA criticality on placed-wire estimates.
    ///     crit_norm: "required_time" (1 - s/D_req) or "wns_relaxed" (required times shifted by a failing WNS).
    ///     delay_model: "exact_search" (pip-graph shortest path) or "predicted" (Manhattan, as upstream).
    ///     tail_gain: Stop once the accept rate collapses and an iteration gains under this wirelength fraction; None keeps upstream's rule.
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
        let delays = match delay_model {
            "exact_search" => RefineDelays::ExactSearch,
            "predicted" => RefineDelays::Predicted,
            other => {
                return Err(PyValueError::new_err(format!(
                    "Unknown delay_model: {other}. Available: exact_search, predicted"
                )))
            }
        };
        let crit_norm = match crit_norm {
            "required_time" => CritNorm::RequiredTime,
            "wns_relaxed" => CritNorm::WnsRelaxed,
            other => {
                return Err(PyValueError::new_err(format!(
                    "Unknown crit_norm: {other}. Available: required_time, wns_relaxed"
                )))
            }
        };
        let cfg = RefineCfg {
            timing_driven,
            crit_norm,
            delays,
            tail_gain,
            ..RefineCfg::default()
        };
        refine_placement(&mut self.ctx, &cfg)
            .and_then(|_| PlacerPipeline::validate(&self.ctx))
            .map_err(|e| PyRuntimeError::new_err(format!("Refine placer error: {e}")))
    }

    /// Fix setup violations with moves and replicas, then large hold violations with LUT1 buffers.
    /// Then move cells again by trial routes of the critical connections.
    ///
    /// Call it between placement and routing. Returns a one-line summary.
    fn phys_opt(&mut self) -> PyResult<String> {
        flow::phys_opt(&mut self.ctx)
            .map(|stats| stats.to_string())
            .map_err(|e| PyRuntimeError::new_err(e.to_string()))
    }

    /// Route every unrouted connection, keeping the routes that exist. A failure leaves the
    /// routes as they were.
    ///
    /// Args:
    ///     router: Router name ("nroute", "raster", "corridor", or "native-router2").
    ///     bb_margin: Bounding box margin in tiles for A* pruning. Default 3.
    ///     max_iterations: Max routing iterations. nRoute default 50.
    ///     skip_unplaced: If true, skip nets whose driver cell is not placed. Default false.
    ///     timing_driven: Weight each connection's delay by its STA criticality (nroute only). Default false.
    ///     native_binary: Path to Python-enabled nextpnr-generic for native-router2.
    ///     seed: Native router2 seed.
    #[pyo3(signature = (*, router="nroute", bb_margin=None, max_iterations=None, skip_unplaced=false, timing_driven=false, native_binary=None, seed=1))]
    #[expect(clippy::too_many_arguments)]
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
        use ::eisenjoch::router::route;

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
                let nets = routable_nets(&self.ctx, skip_unplaced);
                route(&mut self.ctx, &NativeRouter2, &cfg, &nets)
                    .map_err(|e| PyRuntimeError::new_err(format!("Native router2 error: {e}")))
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
                let nets = routable_nets(&self.ctx, skip_unplaced);
                route(&mut self.ctx, &NRoute, &cfg, &nets)
                    .map_err(|e| PyRuntimeError::new_err(format!("nRoute error: {e}")))
            }
            RouterKind::Raster => {
                let mut cfg = RasterRouterCfg::default();
                if let Some(iters) = max_iterations {
                    cfg.max_iterations = iters;
                }
                cfg.verbose = true;
                let nets = routable_nets(&self.ctx, skip_unplaced);
                route(&mut self.ctx, &RasterRouter, &cfg, &nets)
                    .map_err(|e| PyRuntimeError::new_err(format!("RasterRouter error: {e}")))
            }
            RouterKind::Corridor => {
                let mut cfg = RasterRouterCfg {
                    use_corridor: true,
                    max_iterations: 1,
                    ..RasterRouterCfg::default()
                };
                if let Some(iters) = max_iterations {
                    cfg.max_iterations = iters;
                }
                let nets = routable_nets(&self.ctx, skip_unplaced);
                route(&mut self.ctx, &RasterRouter, &cfg, &nets)
                    .map_err(|e| PyRuntimeError::new_err(format!("RasterRouter error: {e}")))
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
            FlowError::Timing(e) => sta_error(e),
            e => PyValueError::new_err(e.to_string()),
        })
    }

    /// Apply FABulous PCF commands to the unpacked design; returns one log line per command.
    ///
    /// Raises ValueError on a malformed command or one naming something the design or chipdb
    /// lacks. Commands before the failing one stay applied.
    #[pyo3(signature = (*, pcf))]
    fn apply_pcf(&mut self, pcf: &str) -> PyResult<Vec<String>> {
        let commands = pcf::parse(pcf).map_err(|e| PyValueError::new_err(e.to_string()))?;
        let applied = pcf::apply(&mut self.ctx, &commands)
            .map_err(|e| PyValueError::new_err(e.to_string()))?;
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
            .map_err(|e| PyValueError::new_err(e.to_string()))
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
        let stage = match stage {
            "placed" => InterconnectStage::Placed,
            "routed" => InterconnectStage::Routed,
            other => {
                return Err(PyValueError::new_err(format!(
                    "Unknown timing stage: {other}. Available: placed, routed"
                )))
            }
        };
        let model = InterconnectModel::new(
            &self.ctx,
            NOTIONAL_CLASSLESS_PIPS,
            PlacedEstimate::ExactSearch,
        )
        .map_err(|e| sta_error(StaSessionError::from(e)))?;
        let session = StaSession::build(&self.ctx, model, stage)
            .and_then(|session| session.with_clock_skew(&self.ctx))
            .map_err(sta_error)?;
        let report = session
            .report(&self.ctx, paths_per_domain)
            .map_err(sta_error)?;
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
    fn routed_back_annotation(&self) -> PyResult<PyBackAnnotation> {
        let model = InterconnectModel::new(
            &self.ctx,
            NOTIONAL_CLASSLESS_PIPS,
            PlacedEstimate::ExactSearch,
        )
        .map_err(|e| sta_error(StaSessionError::from(e)))?;
        routed_back_annotation(&self.ctx, &model)
            .map(PyBackAnnotation::from)
            .map_err(sta_error)
    }

    /// Raise RuntimeError when the chip database has no FASM names, which `fasm_text` needs.
    fn require_fasm_names(&self) -> PyResult<()> {
        fasm::fasm_section(&self.ctx)
            .map(|_| ())
            .map_err(|error| PyRuntimeError::new_err(error.to_string()))
    }

    /// FASM features of the routed design, named by the FASM section of the chip database.
    ///
    /// Raises RuntimeError when the section does not name what the design uses, a cell is unplaced
    /// or a parameter has no exact bits.
    fn fasm_features(&self) -> PyResult<Vec<PyFasmFeature>> {
        fasm::fasm_features(&self.ctx)
            .map(|features| features.into_iter().map(PyFasmFeature::from).collect())
            .map_err(|error| PyRuntimeError::new_err(error.to_string()))
    }

    /// The routed design as FASM text, one feature per line.
    ///
    /// Raises RuntimeError for the same reasons as `fasm_features`.
    fn fasm_text(&self) -> PyResult<String> {
        fasm::fasm_text(&self.ctx).map_err(|error| PyRuntimeError::new_err(error.to_string()))
    }

    /// `fasm_text` with the producer, part and design, the site of each cell and the net of each
    /// routed feature as annotations. `fasmpp lift` reads them.
    ///
    /// `part` may be left out for a chip database of one part. Raises RuntimeError for the same
    /// reasons as `fasm_features`, or when the part is not clear or a cell has no site.
    #[pyo3(signature = (part = None))]
    fn annotated_fasm_text(&self, part: Option<&str>) -> PyResult<String> {
        fasm::annotated_fasm_text(&self.ctx, part)
            .map_err(|error| PyRuntimeError::new_err(error.to_string()))
    }

    /// The part of the chip database that `part` names, or its only part.
    ///
    /// Raises RuntimeError when the chip database does not serve `part`, or serves several parts
    /// and `part` is None.
    #[pyo3(signature = (part = None))]
    fn fasm_part(&self, part: Option<&str>) -> PyResult<&str> {
        fasm::design_part(&self.ctx, part)
            .map_err(|error| PyRuntimeError::new_err(error.to_string()))
    }

    /// Route constant net `net` onto one of `wires` (named `tile/wire`) through free wires.
    ///
    /// Returns the first name in `wires` for the node it reached. Raises ValueError for an
    /// unknown net or wire name, RuntimeError when `net` is not constant or no free chain
    /// from a constant wire reaches any of `wires`.
    #[pyo3(signature = (net, *, wires))]
    fn tie_off(&mut self, net: &str, wires: Vec<String>) -> PyResult<String> {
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
            .map_err(|error| PyValueError::new_err(error.to_string()))?;
        let tied = ::eisenjoch::router::tie_off::tie_off(&mut self.ctx, net_id, &candidates)
            .map_err(|error| PyRuntimeError::new_err(format!("Tie-off of {net}: {error}")))?;
        let index = candidates
            .iter()
            .position(|&wire| wire == tied)
            .expect("tie_off returns one of its candidates");
        Ok(wires[index].clone())
    }

    /// Set each of `features` on BEL `bel` (named `tile/bel`) through a placeholder cell of its type.
    ///
    /// Returns False, adding nothing, when a cell already holds `bel`. Raises ValueError for an
    /// unknown BEL name.
    #[pyo3(signature = (bel, *, features))]
    fn configure_unused_bel(&mut self, bel: &str, features: Vec<String>) -> PyResult<bool> {
        let bel_id = self
            .ctx
            .chipdb()
            .bel_by_name(bel)
            .map_err(|error| PyValueError::new_err(error.to_string()))?;
        let features: Vec<&str> = features.iter().map(String::as_str).collect();
        Ok(
            ::eisenjoch::router::tie_off::configure_unused_bel(&mut self.ctx, bel_id, &features)
                .is_some(),
        )
    }

    /// The routed design as nextpnr `write_json` text, with NEXTPNR_BEL on cells and ROUTING on nets.
    ///
    /// Raises RuntimeError when a property is an integer wider than 32 bits.
    fn routed_json(&self) -> PyResult<String> {
        let json =
            routed_json(&self.ctx).map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
        Ok(serde_json::to_string_pretty(&json).expect("a JSON value serialises"))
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

fn sta_error(error: StaSessionError) -> PyErr {
    PyRuntimeError::new_err(format!("Timing analysis error: {error}"))
}

fn ideal_net_criticality(ctx: &Context) -> Result<FxHashMap<NetId, f32>, StaSessionError> {
    let model = InterconnectModel::new(ctx, NOTIONAL_CLASSLESS_PIPS, PlacedEstimate::ExactSearch)?;
    let session = StaSession::build_ideal(ctx, model)?;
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
