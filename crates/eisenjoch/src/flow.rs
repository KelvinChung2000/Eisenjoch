//! The default `eisenjoch` flow as one call: pack, constrain clocks, place with
//! HeAP, refine, route with nRoute, sign off timing and write outputs. A
//! [`Live`] passed to [`run`] watches progress and can cancel between and within steps.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use thiserror::Error;

use crate::chipdb::ChipDb;
use crate::common::DelayT;
use crate::context::{fixup_lut_pairs, Context};
use crate::live::{Cancelled, Live, LiveProgress};
use crate::netlist::NetId;
use crate::output::fasm::{fasm_section, fasm_text, FasmError};
use crate::output::report_json::pnr_report;
use crate::output::routed_json::{routed_json, RoutedJsonError};
use crate::pcf::{self, Applied, Located};
use crate::placer::heap::{PlacerHeap, PlacerHeapCfg};
use crate::placer::{
    refine_placement, PhysOptStats, Placer, PlacerError, PlacerPipeline, RefineCfg,
};
use crate::router::net::collect_routable_nets;
use crate::router::nroute::{NRouteCfg, TimingDrivenCfg};
use crate::router::{NRoute, RouterError};
use crate::sta::{
    apply_sdc, register_clock_nets, ClockSkewError, ClockSkewTable, CritNorm, InterconnectModel,
    InterconnectStage, StaSession, StaSessionError, TimingReport, NOTIONAL_CLASSLESS_PIPS,
};

/// The clock target, in MHz, of a flow given no frequency, as nextpnr's default.
pub const DEFAULT_TARGET_MHZ: f64 = 12.0;
const PS_PER_US: f64 = 1_000_000.0;
const HEAP_CONGESTION_WEIGHT: f64 = 1.0;

/// What the flow reads, how it times the design, and what it writes.
#[derive(Debug, Clone)]
pub struct FlowOptions {
    pub chipdb: PathBuf,
    /// The synthesised Yosys JSON netlist.
    pub netlist: PathBuf,
    /// PCF physical constraints, applied before packing.
    pub pcf: Option<PathBuf>,
    /// The clock skew table of the part; clocks are ideal when `None`.
    pub clock_skew: Option<PathBuf>,
    /// The clock target for every register clock; [`DEFAULT_TARGET_MHZ`] when `None`.
    pub freq_mhz: Option<f64>,
    /// SDC timing constraints, applied after packing. They define the clocks in place of `freq_mhz`.
    pub sdc: Option<PathBuf>,
    pub seed: u64,
    /// Refine and route by STA criticality.
    pub timing_driven: bool,
    /// Succeed even when setup or hold slack is negative.
    pub allow_timing_failure: bool,
    /// Where to write the routed netlist as nextpnr JSON.
    pub routed: Option<PathBuf>,
    pub fasm: Option<PathBuf>,
    /// Where to write the timing and utilisation report in nextpnr's `--report` schema.
    pub report: Option<PathBuf>,
    /// The modulo schedule's initiation interval on a multi-context fabric.
    pub min_ii: Option<std::num::NonZeroU32>,
}

impl FlowOptions {
    pub fn new(chipdb: impl Into<PathBuf>, netlist: impl Into<PathBuf>) -> Self {
        Self {
            chipdb: chipdb.into(),
            netlist: netlist.into(),
            pcf: None,
            clock_skew: None,
            freq_mhz: None,
            sdc: None,
            seed: 1,
            timing_driven: true,
            allow_timing_failure: false,
            routed: None,
            fasm: None,
            report: None,
            min_ii: None,
        }
    }
}

/// What a flow that finished found.
#[derive(Debug, Clone)]
pub struct FlowSummary {
    pub clocks: Vec<String>,
    /// The routed timing report as text.
    pub timing: String,
    /// One message per failed timing check, accepted because the options allow it.
    pub timing_failures: Vec<String>,
}

#[derive(Debug, Error)]
pub enum FlowError {
    #[error(transparent)]
    Cancelled(#[from] Cancelled),
    #[error("Load the chipdb {path}: {message}")]
    Chipdb { path: PathBuf, message: String },
    #[error("Read the netlist {path}: {message}")]
    Netlist { path: PathBuf, message: String },
    #[error("Read the PCF {path}: {message}")]
    Pcf { path: PathBuf, message: String },
    #[error("Read the SDC {path}: {message}")]
    Sdc { path: PathBuf, message: String },
    #[error("A clock target and the SDC {0} both define clocks. Put create_clock in the SDC and give no clock target.")]
    ClocksDefinedTwice(PathBuf),
    #[error(transparent)]
    ClockSkew(#[from] ClockSkewError),
    #[error("Pack the netlist: {0}")]
    Pack(String),
    #[error("Clock frequency must be positive and finite, got {0} MHz")]
    Frequency(f64),
    #[error("No net drives a register clock pin, so timing-driven place and route has no clock. Check that the chipdb has cell timing, or turn timing-driven off.")]
    NoClock,
    #[error("Place: {0}")]
    Place(PlacerError),
    #[error("Refine the placement: {0}")]
    Refine(PlacerError),
    #[error("Optimise the placed design: {0}")]
    PhysOpt(PlacerError),
    #[error("Route: {0}")]
    Route(RouterError),
    #[error("Timing analysis: {0}")]
    Timing(#[from] StaSessionError),
    #[error("Write the routed netlist: {0}")]
    RoutedJson(#[from] RoutedJsonError),
    #[error("Write FASM: {0}")]
    Fasm(#[from] FasmError),
    #[error("Write {path}: {error}")]
    Write {
        path: PathBuf,
        error: std::io::Error,
    },
    #[error("Timing constraints not met: {}", .0.join("; "))]
    TimingFailed(Vec<String>),
}

impl FlowError {
    fn placer(error: PlacerError, wrap: fn(PlacerError) -> Self) -> Self {
        match error {
            PlacerError::Cancelled(cancelled) => Self::Cancelled(cancelled),
            error => wrap(error),
        }
    }
}

/// Load the chipdb and the netlist of `options`, then apply its clock skew table and PCF;
/// `log` receives one line per PCF command.
pub fn load_design(
    options: &FlowOptions,
    live: Option<Arc<Live>>,
    log: &mut dyn FnMut(&str),
) -> Result<Context, FlowError> {
    let chipdb = ChipDb::load(&options.chipdb).map_err(|error| FlowError::Chipdb {
        path: options.chipdb.clone(),
        message: error.to_string(),
    })?;
    let mut ctx = Context::new(chipdb);
    if options.fasm.is_some() {
        fasm_section(&ctx)?;
    }
    if let Some(path) = &options.clock_skew {
        ctx.set_clock_skew(ClockSkewTable::load(path)?)?;
    }
    if let Some(live) = live {
        ctx.attach_live(live);
    }
    let netlist_error = |message: String| FlowError::Netlist {
        path: options.netlist.clone(),
        message,
    };
    let text = std::fs::read_to_string(&options.netlist)
        .map_err(|error| netlist_error(error.to_string()))?;
    ctx.design = crate::frontend::parse_json(&text, &ctx.id_pool)
        .map_err(|error| netlist_error(format!("{error:#}")))?;
    ctx.live_cancelled()?;

    if let Some(path) = &options.pcf {
        for applied in apply_pcf(&mut ctx, path, &read_pcf(path)?)? {
            log(&applied.to_string());
        }
    }
    Ok(ctx)
}

/// Run the flow; `log` receives one line per step and the timing report.
pub fn run(
    options: &FlowOptions,
    live: Option<Arc<Live>>,
    log: &mut dyn FnMut(&str),
) -> Result<FlowSummary, FlowError> {
    if let (Some(_), Some(sdc)) = (options.freq_mhz, &options.sdc) {
        return Err(FlowError::ClocksDefinedTwice(sdc.clone()));
    }
    let mut ctx = load_design(options, live, log)?;
    log("Packing");
    let pack_options = crate::packer::PackOptions {
        min_ii: options.min_ii,
    };
    crate::packer::pack_default_with(&mut ctx, &pack_options)
        .map_err(|error| FlowError::Pack(error.to_string()))?;
    ctx.publish_live(LiveProgress::bound("pack", None));
    let clocks = constrain(&mut ctx, options, log)?;
    ctx.live_cancelled()?;

    log("Placing with HeAP");
    place(&mut ctx, options)?;
    log("Refining the placement");
    refine(&mut ctx, options)?;
    if options.timing_driven {
        log("Optimising the placed design");
        log(&phys_opt(&mut ctx)?.to_string());
    }
    log("Routing with nRoute");
    fixup_lut_pairs(&mut ctx);
    let nets = collect_routable_nets(&ctx);
    route(&mut ctx, options, &nets)?;
    ctx.live_cancelled()?;

    let report = routed_timing(&ctx)?;
    let timing = report.to_string();
    log(&timing);
    write_outputs(&ctx, options, &report)?;
    let timing_failures = timing_failures(&report);
    for failure in &timing_failures {
        log(&format!("Timing check failed: {failure}"));
    }
    if !timing_failures.is_empty() && !options.allow_timing_failure {
        return Err(FlowError::TimingFailed(timing_failures));
    }
    Ok(FlowSummary {
        clocks,
        timing,
        timing_failures,
    })
}

/// The commands of the PCF at `path`, for [`apply_pcf`].
pub fn read_pcf(path: &Path) -> Result<Vec<Located>, FlowError> {
    let text = std::fs::read_to_string(path).map_err(|error| pcf_error(path, &error))?;
    pcf::parse(&text).map_err(|error| pcf_error(path, &error))
}

/// Apply `commands` of the PCF at `path`, which only an error names.
pub fn apply_pcf(
    ctx: &mut Context,
    path: &Path,
    commands: &[Located],
) -> Result<Vec<Applied>, FlowError> {
    pcf::apply(ctx, commands).map_err(|error| pcf_error(path, &error))
}

fn pcf_error(path: &Path, error: &impl std::error::Error) -> FlowError {
    FlowError::Pcf {
        path: path.to_path_buf(),
        message: error.to_string(),
    }
}

/// Constrain the clocks of a packed design with the SDC of `options`, or else with its clock
/// target; returns the names of the register clock nets. `log` receives what it did.
pub fn constrain(
    ctx: &mut Context,
    options: &FlowOptions,
    log: &mut dyn FnMut(&str),
) -> Result<Vec<String>, FlowError> {
    if let Some(path) = &options.sdc {
        load_sdc(ctx, path)?;
        log(&format!("Loaded SDC constraints from {}", path.display()));
        return register_clock_names(ctx);
    }
    let target_mhz = options.freq_mhz.unwrap_or(DEFAULT_TARGET_MHZ);
    let clocks = constrain_clocks(ctx, target_mhz)?;
    if options.timing_driven && clocks.is_empty() {
        return Err(FlowError::NoClock);
    }
    log(&format!(
        "Clocks {}, each without a constraint now at {target_mhz} MHz",
        if clocks.is_empty() {
            "no net".to_owned()
        } else {
            clocks.join(", ")
        }
    ));
    Ok(clocks)
}

/// Add the SDC at `path` to the constraints of a packed design.
pub fn load_sdc(ctx: &mut Context, path: &Path) -> Result<(), FlowError> {
    let error = |message: String| FlowError::Sdc {
        path: path.to_path_buf(),
        message,
    };
    let sdc = std::fs::read_to_string(path).map_err(|e| error(e.to_string()))?;
    apply_sdc(ctx, &sdc).map_err(|e| error(e.to_string()))
}

/// The clock period, in ps, of a positive finite `freq_mhz`.
pub fn clock_period_ps(freq_mhz: f64) -> DelayT {
    (PS_PER_US / freq_mhz).round() as DelayT
}

/// Constrain every unconstrained net that drives a register clock pin to `freq_mhz`; returns the
/// names of all register clock nets, including those a PCF or an earlier call already constrained.
pub fn constrain_clocks(ctx: &mut Context, freq_mhz: f64) -> Result<Vec<String>, FlowError> {
    if !(freq_mhz.is_finite() && freq_mhz > 0.0) {
        return Err(FlowError::Frequency(freq_mhz));
    }
    let period_ps = clock_period_ps(freq_mhz);
    for net in register_clock_nets(ctx).map_err(StaSessionError::from)? {
        if ctx.design.net(net).clock_constraint == 0 {
            ctx.design.net_edit(net).set_clock_constraint(period_ps);
        }
    }
    register_clock_names(ctx)
}

fn register_clock_names(ctx: &Context) -> Result<Vec<String>, FlowError> {
    let nets = register_clock_nets(ctx).map_err(StaSessionError::from)?;
    Ok(nets
        .iter()
        .map(|&net| ctx.name_of(ctx.design.net(net).name).to_owned())
        .collect())
}

/// Place the design with HeAP, seeded from `options.seed`.
pub fn place(ctx: &mut Context, options: &FlowOptions) -> Result<(), FlowError> {
    let heap = PlacerHeapCfg {
        seed: options.seed,
        congestion_weight: HEAP_CONGESTION_WEIGHT,
        ..PlacerHeapCfg::default()
    };
    PlacerHeap
        .place(ctx, &heap)
        .map_err(|error| FlowError::placer(error, FlowError::Place))?;
    ctx.publish_live(LiveProgress::bound("placed", None));
    Ok(())
}

/// Refine the placement, by STA criticality when `options.timing_driven`, then validate it.
pub fn refine(ctx: &mut Context, options: &FlowOptions) -> Result<(), FlowError> {
    let refine = RefineCfg {
        timing_driven: options.timing_driven,
        crit_norm: CritNorm::WnsRelaxed,
        ..RefineCfg::default()
    };
    refine_placement(ctx, &refine)
        .and_then(|_| PlacerPipeline::validate(ctx))
        .map_err(|error| FlowError::placer(error, FlowError::Refine))?;
    ctx.publish_live(LiveProgress::bound("refined", None));
    Ok(())
}

/// Fix setup and large hold violations of the refined placement with
/// [`crate::placer::phys_opt()`], then validate it.
pub fn phys_opt(ctx: &mut Context) -> Result<PhysOptStats, FlowError> {
    let stats = crate::placer::phys_opt(ctx)
        .and_then(|stats| PlacerPipeline::validate(ctx).map(|()| stats))
        .map_err(|error| FlowError::placer(error, FlowError::PhysOpt))?;
    ctx.publish_live(LiveProgress::bound("optimised", None));
    Ok(stats)
}

/// Route `nets` with nRoute through [`crate::router::route`], timing-driven when
/// `options.timing_driven`.
pub fn route(ctx: &mut Context, options: &FlowOptions, nets: &[NetId]) -> Result<(), FlowError> {
    let router = NRouteCfg {
        timing: options.timing_driven.then(TimingDrivenCfg::default),
        ..NRouteCfg::default()
    };
    crate::router::route(ctx, &NRoute, &router, nets).map_err(|error| match error {
        RouterError::Cancelled(cancelled) => FlowError::Cancelled(cancelled),
        error => FlowError::Route(error),
    })?;
    ctx.publish_live(LiveProgress::bound("routed", None));
    Ok(())
}

/// Write the report, routed JSON and FASM that `options` names, overwriting each file.
/// A design that fails timing gets no FASM unless `options.allow_timing_failure`.
pub fn write_outputs(
    ctx: &Context,
    options: &FlowOptions,
    report: &TimingReport,
) -> Result<(), FlowError> {
    if let Some(path) = &options.report {
        write(path, pretty(&pnr_report(ctx, report)))?;
    }
    if let Some(path) = &options.routed {
        write(path, pretty(&routed_json(ctx)?))?;
    }
    let accepted = options.allow_timing_failure || timing_failures(report).is_empty();
    if let Some(path) = options.fasm.as_ref().filter(|_| accepted) {
        write(path, fasm_text(ctx)?)?;
    }
    Ok(())
}

/// Time the routed design with the interconnect model the flow signs off with.
pub fn routed_timing(ctx: &Context) -> Result<TimingReport, StaSessionError> {
    let model = InterconnectModel::new(ctx, NOTIONAL_CLASSLESS_PIPS)?;
    StaSession::build(ctx, model, InterconnectStage::Routed)?
        .with_clock_skew(ctx)?
        .report(ctx, 1)
}

/// One message per failed sign-off check; none means timing is met.
pub fn timing_failures(report: &TimingReport) -> Vec<String> {
    let ns = |value: Option<f64>| value.map_or_else(|| "?".to_owned(), |ns| format!("{ns:.3}"));
    let mut failures = Vec::new();
    if report.endpoints() == 0 {
        failures.push("no setup endpoint is constrained; check the clock definitions".to_owned());
    }
    if report.failing_endpoints() > 0 {
        failures.push(format!(
            "setup WNS {} ns, {}/{} endpoints failing",
            ns(report.wns_ns()),
            report.failing_endpoints(),
            report.endpoints()
        ));
    }
    if report.hold_failing_endpoints() > 0 {
        failures.push(format!(
            "hold WNS {} ns, {}/{} endpoints failing",
            ns(report.hold_wns_ns()),
            report.hold_failing_endpoints(),
            report.hold_endpoints()
        ));
    }
    failures
}

fn pretty(json: &impl Serialize) -> String {
    serde_json::to_string_pretty(json).expect("string-keyed maps serialise")
}

fn write(path: &Path, contents: String) -> Result<(), FlowError> {
    std::fs::write(path, contents).map_err(|error| FlowError::Write {
        path: path.to_owned(),
        error,
    })
}
