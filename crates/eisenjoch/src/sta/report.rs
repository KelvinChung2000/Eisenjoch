use std::collections::BTreeMap;
use std::fmt;

use rusteda_core::diag::Diag;
use ruststa::engine::incr::{PathPin, PathStart, ReportedPath};
use ruststa::engine::prop::exceptions::resolve::{AnalysisKind, PathAnalysisResolution};
use ruststa::engine::types::{An, ClockId, NodeId, Tr};

use super::session::{DomainSummary, StaSession, StaSessionError, UncheckedEndpoints};
use super::NetSink;
use crate::common::ClockEdge;
use crate::context::Context;
use crate::netlist::CellPin;

pub(crate) const MHZ_NS: f64 = 1000.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterSide {
    Capture,
    Launch,
}

/// A port of the `register`-th NextCycle register on the route to `sink`, counted from the driver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NextCyclePoint {
    pub sink: NetSink,
    pub register: u32,
    pub side: RegisterSide,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathPoint {
    Pin(CellPin),
    NextCycle(NextCyclePoint),
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathPinReport {
    pub point: PathPoint,
    pub pin: String,
    pub arrival_ns: f64,
    /// Delay of the arc into this pin. On the first pin, its seeded arrival or launch delay.
    pub delay_ns: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathReport {
    pub slack_ns: f64,
    pub launch_edge: ClockEdge,
    pub capture_edge: ClockEdge,
    /// The launching register's clock pin. `None` when an input delay or a clock source seeds the path.
    pub launch_clock_pin: Option<CellPin>,
    pub pins: Vec<PathPinReport>,
    /// The capture setup time plus clock uncertainty.
    pub setup_ns: f64,
    /// Launch less capture clock delay, less the pessimism credit. Positive skew lowers the slack.
    pub clock_skew_ns: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DomainReport {
    pub launch: String,
    pub capture: String,
    pub summary: DomainSummary,
    pub capture_period_ns: f64,
    /// The highest frequency of the clock at which every setup path meets its check, with the same
    /// delays and duty cycle. `None` between two clocks, or when the period limits no path.
    pub fmax_mhz: Option<f64>,
    pub worst_paths: Vec<PathReport>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HoldReport {
    pub launch: String,
    pub capture: String,
    pub summary: DomainSummary,
    pub capture_period_ns: f64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClockModel {
    Ideal,
    /// Clock delays and pessimism credits from the clock skew table of `part`.
    Skewed {
        part: String,
    },
}

impl fmt::Display for ClockModel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ideal => write!(f, "clock skew is not modelled, every clock is ideal"),
            Self::Skewed { part } => write!(f, "clock skew from the table of {part}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimingReport {
    pub clock_model: ClockModel,
    pub domains: Vec<DomainReport>,
    pub hold: Vec<HoldReport>,
    pub unchecked: UncheckedEndpoints,
    pub black_boxes: BTreeMap<String, usize>,
    /// What RustSTA says about the constraints and the netlist, such as a constraint it ignores.
    pub diagnostics: Vec<Diag>,
}

impl TimingReport {
    pub fn wns_ns(&self) -> Option<f64> {
        self.domains
            .iter()
            .map(|domain| domain.summary.wns_ns)
            .reduce(f64::min)
    }

    pub fn tns_ns(&self) -> f64 {
        self.domains
            .iter()
            .map(|domain| domain.summary.tns_ns)
            .sum()
    }

    pub fn fmax_mhz(&self) -> Option<f64> {
        self.domains
            .iter()
            .filter_map(|domain| domain.fmax_mhz)
            .reduce(f64::min)
    }

    pub fn endpoints(&self) -> usize {
        self.domains
            .iter()
            .map(|domain| domain.summary.endpoints)
            .sum()
    }

    pub fn failing_endpoints(&self) -> usize {
        self.domains
            .iter()
            .map(|domain| domain.summary.failing_endpoints)
            .sum()
    }

    pub fn hold_wns_ns(&self) -> Option<f64> {
        self.hold
            .iter()
            .map(|pair| pair.summary.wns_ns)
            .reduce(f64::min)
    }

    pub fn hold_tns_ns(&self) -> f64 {
        self.hold.iter().map(|pair| pair.summary.tns_ns).sum()
    }

    pub fn hold_endpoints(&self) -> usize {
        self.hold.iter().map(|pair| pair.summary.endpoints).sum()
    }

    pub fn hold_failing_endpoints(&self) -> usize {
        self.hold
            .iter()
            .map(|pair| pair.summary.failing_endpoints)
            .sum()
    }
}

impl fmt::Display for TimingReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{}", self.clock_model)?;
        for domain in &self.domains {
            let summary = &domain.summary;
            write!(
                f,
                "{} -> {}: WNS {:.3} ns, TNS {:.3} ns, {}/{} endpoints failing",
                domain.launch,
                domain.capture,
                summary.wns_ns,
                summary.tns_ns,
                summary.failing_endpoints,
                summary.endpoints,
            )?;
            match domain.fmax_mhz {
                Some(fmax) => writeln!(f, ", Fmax {fmax:.2} MHz")?,
                None => writeln!(f)?,
            }
            for path in &domain.worst_paths {
                match path.clock_skew_ns {
                    0.0 => writeln!(f, "  slack {:.3} ns", path.slack_ns)?,
                    skew => writeln!(
                        f,
                        "  slack {:.3} ns, clock skew {skew:.3} ns",
                        path.slack_ns
                    )?,
                }
                for pin in &path.pins {
                    writeln!(f, "    {:>10.3} ns  {}", pin.arrival_ns, pin.pin)?;
                }
            }
        }
        for pair in &self.hold {
            let summary = &pair.summary;
            writeln!(
                f,
                "{} -> {} hold: WNS {:.3} ns, TNS {:.3} ns, {}/{} endpoints failing",
                pair.launch,
                pair.capture,
                summary.wns_ns,
                summary.tns_ns,
                summary.failing_endpoints,
                summary.endpoints,
            )?;
        }
        let UncheckedEndpoints {
            unclocked,
            no_launch,
            no_capture,
            excluded,
        } = self.unchecked;
        for (endpoints, reason) in [
            (unclocked, "no defined clock reaches their register"),
            (no_launch, "no clock or input delay reaches them"),
            (no_capture, "paths end there without an output delay"),
            (excluded, "a false path or clock group excludes them"),
        ] {
            if endpoints > 0 {
                writeln!(f, "unchecked endpoints: {endpoints}, {reason}")?;
            }
        }
        for (cell_type, cells) in &self.black_boxes {
            writeln!(f, "untimed black box: {cells} cells of type {cell_type}")?;
        }
        for diagnostic in &self.diagnostics {
            writeln!(f, "{diagnostic}")?;
        }
        Ok(())
    }
}

impl StaSession {
    pub fn report(
        &self,
        ctx: &Context,
        paths_per_pair: usize,
    ) -> Result<TimingReport, StaSessionError> {
        let session = self.sta().session();
        let clocks = &session.state().constraints.clocks;
        let corner = &session.default_corner().corner_name;
        let pair_paths = session.worst_paths(corner, An::Late, paths_per_pair)?;
        let domains = self
            .domains()
            .iter()
            .map(|summary| {
                let paths = pair_paths
                    .iter()
                    .find(|pair| (pair.launch, pair.capture) == (summary.launch, summary.capture))
                    .map(|pair| &pair.paths[..])
                    .expect("RustSTA reports every domain pair with setup checks");
                let fmax_mhz = (summary.launch == summary.capture)
                    .then(|| self.min_period_ns(summary.launch))
                    .flatten()
                    .map(|period_ns| MHZ_NS / period_ns);
                DomainReport {
                    launch: clocks[summary.launch.index()].name.clone(),
                    capture: clocks[summary.capture.index()].name.clone(),
                    summary: *summary,
                    capture_period_ns: clocks[summary.capture.index()].period_ns,
                    fmax_mhz,
                    worst_paths: paths
                        .iter()
                        .map(|path| self.path_report(ctx, path))
                        .collect(),
                }
            })
            .collect();
        let hold = self
            .hold_domains()
            .iter()
            .map(|summary| HoldReport {
                launch: clocks[summary.launch.index()].name.clone(),
                capture: clocks[summary.capture.index()].name.clone(),
                summary: *summary,
                capture_period_ns: clocks[summary.capture.index()].period_ns,
            })
            .collect();
        let clock_model = match (session.clock_skew(corner), ctx.clock_skew()) {
            (Some(_), Some(table)) => ClockModel::Skewed {
                part: table.part().to_owned(),
            },
            _ => ClockModel::Ideal,
        };
        Ok(TimingReport {
            clock_model,
            domains,
            hold,
            unchecked: self.unchecked_endpoints(),
            black_boxes: self.sta().black_boxes().clone(),
            diagnostics: self.sta().diagnostics().cloned().collect(),
        })
    }

    /// The shortest period of `clock` that meets the setup checks between its own edges. A check spans
    /// `relation / period` periods, so shortening the period by 1 ns costs it that many ns of slack.
    fn min_period_ns(&self, clock: ClockId) -> Option<f64> {
        let session = self.sta().session();
        let corner = session.default_corner();
        let period_ns = session.state().constraints.clocks[clock.index()].period_ns;
        let mut exceptions = corner.exceptions.clone();
        corner
            .endpoints
            .records
            .iter()
            .filter(|check| check.kind.is_setup_family())
            .filter(|check| (check.launch_clock, check.capture_clock) == (clock, clock))
            .filter(|check| check.relation > 0.0)
            .filter(|check| {
                let resolution = exceptions.resolve(
                    corner.tags.tag(check.tag),
                    check.endpoint,
                    check.data_tr,
                    (check.capture_clock, check.capture_edge),
                    AnalysisKind::Setup,
                );
                !matches!(resolution, PathAnalysisResolution::TimedMaxDelay { .. })
            })
            .map(|check| period_ns - check.slack * (period_ns / check.relation))
            .filter(|&min_period_ns| min_period_ns > 0.0)
            .reduce(f64::max)
    }

    fn path_report(&self, ctx: &Context, path: &ReportedPath) -> PathReport {
        let (launch_clock_pin, start_delay_ns) = match path.launch {
            PathStart::Seed => (None, path.start.arrival_ns),
            PathStart::Launch {
                clock_pin,
                delay_ns,
                ..
            } => (Some(self.cell_pin(clock_pin)), delay_ns),
        };
        let pins = std::iter::once((&path.start, start_delay_ns))
            .chain(path.steps.iter().map(|step| (&step.pin, step.delay_ns)))
            .map(|(pin, delay_ns)| self.pin_report(ctx, pin, delay_ns))
            .collect();
        let skew = self.path_skew(path);
        PathReport {
            slack_ns: path.record.slack,
            launch_edge: clock_edge(path.record.launch_edge),
            capture_edge: clock_edge(path.record.capture_edge),
            launch_clock_pin,
            pins,
            setup_ns: path.record.relation - path.record.required + skew.capture_gain_ns,
            clock_skew_ns: skew.launch_ns - skew.capture_gain_ns,
        }
    }

    fn path_skew(&self, path: &ReportedPath) -> PathSkew {
        let session = self.sta().session();
        let pin_skew = |node: NodeId| {
            let skew = session.clock_skew(&session.default_corner().corner_name)?;
            let key = self.sta().ids().pins[&self.cell_pin(node)].key;
            Some((skew, skew.pin(key)?))
        };
        let launch = match path.launch {
            PathStart::Seed => None,
            PathStart::Launch { clock_pin, .. } => pin_skew(clock_pin),
        };
        let capture = path.record.clock_pin.and_then(pin_skew);
        let credit_ns = match (launch, capture) {
            (Some((skew, launch)), Some((_, capture)))
                if path.record.launch_clock == path.record.capture_clock =>
            {
                skew.credit_ns(AnalysisKind::Setup, launch.class, capture.class)
            }
            _ => 0.0,
        };
        PathSkew {
            launch_ns: launch.map_or(0.0, |(_, pin)| pin.launch_late_ns),
            capture_gain_ns: capture.map_or(0.0, |(_, pin)| pin.capture_setup_ns) + credit_ns,
        }
    }

    fn pin_report(&self, ctx: &Context, pin: &PathPin, delay_ns: f64) -> PathPinReport {
        let ids = self.sta().ids();
        let point = match (
            ids.node_pins[pin.node.index()],
            ids.next_cycle_points.get(&pin.node),
        ) {
            (Some(cell_pin), _) => PathPoint::Pin(cell_pin),
            (None, Some(&point)) => PathPoint::NextCycle(point),
            (None, None) => unreachable!(
                "every timing graph node is a design pin, port or NextCycle register port"
            ),
        };
        PathPinReport {
            point,
            pin: point.name(ctx),
            arrival_ns: pin.arrival_ns,
            delay_ns,
        }
    }

    fn cell_pin(&self, node: NodeId) -> CellPin {
        self.sta().ids().node_pins[node.index()]
            .expect("every timing graph node is a design pin or port")
    }
}

struct PathSkew {
    launch_ns: f64,
    /// Capture clock delay plus the pessimism credit.
    capture_gain_ns: f64,
}

impl PathPoint {
    pub fn name(self, ctx: &Context) -> String {
        match self {
            Self::Pin(pin) => format!("{}/{}", ctx.cell(pin.cell).name(), ctx.name_of(pin.port)),
            Self::NextCycle(point) => {
                format!("{}/{}", point.register_name(ctx), point.side.port_name())
            }
        }
    }
}

impl RegisterSide {
    pub fn port_name(self) -> &'static str {
        match self {
            Self::Capture => "capture",
            Self::Launch => "launch",
        }
    }
}

impl NextCyclePoint {
    pub fn register_name(self, ctx: &Context) -> String {
        format!(
            "{}$user{}$next_cycle{}",
            ctx.name_of(ctx.design.net(self.sink.net).name),
            self.sink.user,
            self.register,
        )
    }
}

fn clock_edge(tr: Tr) -> ClockEdge {
    match tr {
        Tr::Rise => ClockEdge::Rising,
        Tr::Fall => ClockEdge::Falling,
    }
}
