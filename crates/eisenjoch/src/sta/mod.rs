mod back_annotation;
mod clock_skew;
mod criticality;
mod delay_search;
mod interconnect;
mod library;
mod report;
mod role;
mod session;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use rustc_hash::{FxHashMap, FxHashSet};
use rusteda_core::diag::{Diag, Severity};
use rusteda_core::liberty::{Direction, Library};
use rusteda_core::netlist::{self as gate, Conn, GateNetlist, NetlistError, PinDir, PortDir};
use rusteda_formats::sdc::{self, Sdc};
use ruststa::engine::analysis::{AnalysisOptions, WireModelOption};
use ruststa::engine::delay::annotate::DelayAnnotations;
use ruststa::engine::incr::{IncrementalStats, SessionError, SessionNodeKey, TimingSession};
use ruststa::engine::session_api::EndpointSlack;
use ruststa::engine::types::NodeId;
use thiserror::Error;

use crate::chipdb::SpeedGradePod;
use crate::context::{Context, MissingTimingVariant};
use crate::netlist::{CellInfo, CellPin, NetId, NetInfo, PortType};
use library::CellType;
use role::{CellRole, CellTiming, Pad, Roles};

pub use delay_search::SearchedDelays;
pub use interconnect::{
    ClasslessPips, DelayBounds, InterconnectError, InterconnectModel, InterconnectStage,
};

pub use back_annotation::{
    routed_back_annotation, BackAnnotation, CellDelays, InterconnectDelay, IopathDelay, PinRef,
    TimingCheck,
};
pub use clock_skew::{ClockSkewError, ClockSkewTable};
pub use criticality::{CritNorm, PairBudget};
pub(crate) use report::MHZ_NS;
pub use report::{
    ClockModel, DomainReport, HoldReport, NextCyclePoint, PathPinReport, PathPoint, PathReport,
    RegisterSide, TimingReport,
};
pub use ruststa::engine::incr::{ArcTiming, Criticality};
pub use ruststa::engine::types::ClockId;
pub(crate) use session::SLACK_RESOLUTION_NS;
pub use session::{
    DomainSummary, SinkTiming, SlackSummary, StaSession, StaSessionError, UncheckedEndpoints,
    Untimed,
};

pub const NOTIONAL_CLASSLESS_PIPS: ClasslessPips = ClasslessPips::Notional(DelayBounds {
    early_ps: 100,
    late_ps: 100,
});

/// The file name of the constraints of the design in the location of a diagnostic.
const DESIGN_SDC: &str = "SDC";
/// The file name of the constraints that Eisenjoch derives from the netlist.
const DERIVED_SDC: &str = "derived SDC";

/// The notes on which pins the electrical design rule checks of RustSTA skip. Every design gets them,
/// and Eisenjoch reports no result of these checks.
const DESIGN_RULE_COVERAGE: [&str; 4] = ["T0143", "T0145", "T0146", "T0148"];

/// RustSTA warns about an input pin without a net. The cells of the library have no logic function, so
/// a constant on the pin changes no timing arc.
const UNUSED_TABLE_INPUT: Conn = Conn::Const(false);

const PS_IN_NS: f64 = 0.001;
const PS_PER_NS: f64 = 1000.0;

fn is_clock_net(net: &NetInfo) -> bool {
    net.clock_constraint > 0
}

#[derive(Debug, Error)]
pub enum StaBuildError {
    #[error("chipdb has no speed grade {index}")]
    MissingSpeedGrade { index: usize },
    #[error("cell type '{cell_type}' has port '{port}' as both {first:?} and {second:?}")]
    PortTypeConflict {
        cell_type: String,
        port: String,
        first: PortType,
        second: PortType,
    },
    #[error("IO cell '{cell}' is not named after a top-level port")]
    PadWithoutPortName { cell: String },
    #[error("IO cell '{cell}' has {ports} ports, a pad has exactly one")]
    PadPortCount { cell: String, ports: usize },
    #[error("IO buffer '{cell}' has {pad_side} pad-side and {fabric_side} fabric-side connections, a pad has one of each")]
    IoBufferSides {
        cell: String,
        pad_side: usize,
        fabric_side: usize,
    },
    #[error("chipdb has no cell timing variant '{variant}' for cell '{cell}'. Regenerate the chipdb with the timing of each variant that its device section names.")]
    MissingTimingVariant { cell: String, variant: String },
    #[error(transparent)]
    NamedTimingVariant(#[from] MissingTimingVariant),
    #[error("cell '{cell}' sets {feature} to '{value}'. A timing feature is 0 or 1.")]
    InvalidFeature {
        cell: String,
        feature: String,
        value: String,
    },
    #[error("clock net '{net}' has no driver")]
    ClockNetWithoutDriver { net: String },
    #[error("clock net '{net}' is driven by a constant")]
    ClockNetDrivenByConstant { net: String },
    #[error("clock net '{net}' is off chip, between a top-level port and its IO buffer")]
    ClockNetOffChip { net: String },
    #[error("RustSTA netlist: {0}")]
    Netlist(#[from] NetlistError),
    #[error("RustSTA session: {0}")]
    Session(SessionError),
    #[error("RustSTA rejects the constraints or the netlist:\n{}", rendered(.0))]
    Rejected(Vec<Diag>),
    #[error("a NextCycle crossing is a register on the context clock, and the design has {clocks} clock nets. Constrain exactly one clock net.")]
    NextCycleClock { clocks: usize },
    #[error(transparent)]
    Route(#[from] InterconnectError),
}

impl From<SessionError> for StaBuildError {
    fn from(error: SessionError) -> Self {
        match error {
            SessionError::Diag(diags) => Self::Rejected(diags),
            error => Self::Session(error),
        }
    }
}

fn rendered(diags: &[Diag]) -> String {
    let lines: Vec<String> = diags.iter().map(Diag::render).collect();
    lines.join("\n")
}

fn read_sdc(derived: String, design: &str) -> Result<Sdc, StaBuildError> {
    let sources = [
        sdc::Source::new(DERIVED_SDC, derived),
        sdc::Source::new(DESIGN_SDC, design),
    ];
    let (sdc, diags) = sdc::read(&sources, &sdc::Env::default(), &sdc::Limits::default());
    let errors: Vec<Diag> = diags
        .into_iter()
        .filter(|diag| diag.severity == Severity::Error)
        .collect();
    match errors.is_empty() {
        true => Ok(sdc),
        false => Err(StaBuildError::Rejected(errors)),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NetSink {
    pub net: NetId,
    pub user: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinLink {
    pub key: SessionNodeKey,
    pub node: NodeId,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentArc {
    pub from: SessionNodeKey,
    pub to: SessionNodeKey,
    pub arc: usize,
}

#[derive(Debug)]
pub struct StaIds {
    pub pins: FxHashMap<CellPin, PinLink>,
    pub node_pins: Vec<Option<CellPin>>,
    /// The arc into each sink pin: from the driver, or from the last NextCycle register before it.
    pub net_arcs: FxHashMap<NetSink, usize>,
    /// For each sink behind NextCycle registers, the arcs of its segments, driver side first.
    pub next_cycle_segments: FxHashMap<NetSink, Vec<SegmentArc>>,
    pub next_cycle_points: FxHashMap<NodeId, NextCyclePoint>,
    pub off_chip_nets: FxHashSet<NetId>,
}

#[derive(Debug)]
pub struct RustSta {
    session: TimingSession,
    ids: StaIds,
    cell_delays: DelayAnnotations<SessionNodeKey>,
    black_boxes: BTreeMap<String, usize>,
}

fn speed_grade(ctx: &Context) -> Result<&SpeedGradePod, StaBuildError> {
    ctx.speed_grade()
        .ok_or_else(|| StaBuildError::MissingSpeedGrade {
            index: ctx.speed_grade_idx(),
        })
}

/// The nets on the clock pins of registers. A net that a constant drives is not a clock.
pub fn register_clock_nets(ctx: &Context) -> Result<BTreeSet<NetId>, StaBuildError> {
    let speed_grade = speed_grade(ctx)?;
    let roles = role::roles(ctx, speed_grade)?;
    Ok(library::register_clock_nets(ctx, speed_grade, &roles))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Routes {
    Ignored,
    CutAtNextCycle,
}

/// Add `sdc` to the constraints of the design, or leave them as they are if it is rejected.
pub fn apply_sdc(ctx: &mut Context, sdc: &str) -> Result<(), StaBuildError> {
    let accepted = ctx.design.sdc.len();
    ctx.design.sdc.push_str(sdc);
    ctx.design.sdc.push('\n');
    match RustSta::build(ctx) {
        Ok(sta) => {
            for warning in sta
                .diagnostics()
                .filter(|diag| diag.severity == Severity::Warning)
            {
                log::warn!("{warning}");
            }
            Ok(())
        }
        Err(error) => {
            ctx.design.sdc.truncate(accepted);
            Err(error)
        }
    }
}

impl RustSta {
    /// The timing graph of the netlist alone, one arc from each driver to each of its sinks.
    pub fn build(ctx: &Context) -> Result<Self, StaBuildError> {
        Self::assemble(ctx, Routes::Ignored)
    }

    /// The timing graph with each routed NextCycle crossing cut into a register: an output port
    /// captures and an input port launches, both at zero delay on the one clock net.
    pub fn build_routed(ctx: &Context) -> Result<Self, StaBuildError> {
        Self::assemble(ctx, Routes::CutAtNextCycle)
    }

    fn assemble(ctx: &Context, routes: Routes) -> Result<Self, StaBuildError> {
        let speed_grade = speed_grade(ctx)?;
        let roles = role::roles(ctx, speed_grade)?;
        let black_boxes = black_boxes(ctx, &roles);
        let types = library::cell_types(ctx, speed_grade, &roles)?;
        let library = library::library(ctx, &types);
        let register_counts = match routes {
            Routes::Ignored => BTreeMap::new(),
            Routes::CutAtNextCycle => next_cycle_registers(ctx, &roles)?,
        };
        let GateDesign {
            netlist,
            pins,
            registers,
        } = gate_design(ctx, &library, &types, &roles, &register_counts)?;
        let cell_delays = library::cell_delay_annotations(ctx, &roles, &types, &pins);
        let derived = clock_sdc(ctx, &roles)? + &next_cycle_sdc(ctx, &registers)?;
        let sdc = read_sdc(derived, &ctx.design.sdc)?;
        let options = AnalysisOptions {
            wire_model: WireModelOption::Ideal,
            ..AnalysisOptions::default()
        };
        let session = TimingSession::from_sdc(netlist, vec![library], sdc, options)?;
        let ids = link_ids(ctx, &session, roles, pins, &registers);
        let mut sta = Self {
            session,
            ids,
            cell_delays,
            black_boxes,
        };
        sta.set_net_delays(&DelayAnnotations::new())?;
        Ok(sta)
    }

    fn set_net_delays(
        &mut self,
        nets: &DelayAnnotations<SessionNodeKey>,
    ) -> Result<IncrementalStats, SessionError> {
        let mut annotations = self.cell_delays.clone();
        for (&(from, to), &delays) in nets.iter() {
            annotations.insert(from, to, delays);
        }
        let corner = self.session.default_corner().corner_name.clone();
        self.session.set_delay_annotations(&corner, annotations)
    }

    pub fn session(&self) -> &TimingSession {
        &self.session
    }

    /// The warnings and notes of RustSTA about the constraints and the netlist.
    pub fn diagnostics(&self) -> impl Iterator<Item = &Diag> {
        self.session
            .state()
            .diags
            .iter()
            .filter(|diag| !DESIGN_RULE_COVERAGE.contains(&diag.code.as_str()))
    }

    pub fn black_boxes(&self) -> &BTreeMap<String, usize> {
        &self.black_boxes
    }

    pub fn ids(&self) -> &StaIds {
        &self.ids
    }

    pub fn endpoint_slack(&self, pin: CellPin) -> Option<EndpointSlack> {
        let node = self.ids.pins.get(&pin)?.node;
        let record = self
            .session
            .default_corner()
            .endpoints
            .endpoints
            .get(&node)?;
        Some(EndpointSlack {
            setup_ns: record.setup.as_ref().map(|check| check.slack),
            hold_ns: record.hold.as_ref().map(|check| check.slack),
        })
    }
}

struct RegisterPorts {
    name: String,
    capture: u32,
    launch: u32,
}

impl RegisterPorts {
    fn port_name(&self, side: RegisterSide) -> String {
        register_port_name(&self.name, side)
    }
}

fn register_port_name(register: &str, side: RegisterSide) -> String {
    format!("{register}${}", side.port_name())
}

struct GateDesign {
    netlist: GateNetlist,
    pins: FxHashMap<CellPin, SessionNodeKey>,
    registers: BTreeMap<NetSink, Vec<RegisterPorts>>,
}

fn next_cycle_registers(
    ctx: &Context,
    roles: &Roles,
) -> Result<BTreeMap<NetSink, usize>, StaBuildError> {
    let mut registers = BTreeMap::new();
    if !ctx.has_context_crossings() {
        return Ok(registers);
    }
    for (net, info, _) in roles.timed_nets(ctx) {
        for (user, _) in connected_users(info) {
            let sink = NetSink { net, user };
            let count = interconnect::next_cycle_registers(ctx, sink)?;
            if count > 0 {
                registers.insert(sink, count);
            }
        }
    }
    Ok(registers)
}

/// The connected users of a net, by their index in [`NetInfo::users`].
fn connected_users(net: &NetInfo) -> impl Iterator<Item = (u32, CellPin)> + '_ {
    (0..)
        .zip(net.users().iter().copied())
        .filter(|(_, user)| user.is_valid())
}

fn port_bit(port: usize) -> u32 {
    u32::try_from(port).expect("scalar port index fits in u32")
}

fn tie_unused_table_inputs(
    ctx: &Context,
    cell: &CellInfo,
    cell_type: &CellType,
    netlist: &mut GateNetlist,
    inst: gate::InstId,
) -> Result<(), NetlistError> {
    for (name, port) in &cell_type.ports {
        let unused = cell.port_net(port.id).is_none();
        if unused && ctx.is_table_input(cell.cell_type, port.id) {
            netlist.connect(inst, name.as_str(), UNUSED_TABLE_INPUT)?;
        }
    }
    Ok(())
}

fn gate_design(
    ctx: &Context,
    library: &Library,
    types: &BTreeMap<String, CellType>,
    roles: &Roles,
    register_counts: &BTreeMap<NetSink, usize>,
) -> Result<GateDesign, StaBuildError> {
    let mut netlist = GateNetlist::new("top")?;
    let mut cell_types = BTreeMap::new();
    for cell in &library.cells {
        let pins: Vec<(&str, PinDir)> = cell
            .pins
            .iter()
            .map(|pin| (pin.name.as_str(), pin_dir(pin.direction)))
            .collect();
        cell_types.insert(
            cell.name.as_str(),
            netlist.add_cell_type(&cell.name, &pins)?,
        );
    }
    let port_named_pad_nets: FxHashSet<(NetId, &str)> = roles
        .cells
        .values()
        .filter_map(|role| match role {
            CellRole::Pad(Pad {
                name,
                net: Some(net),
                ..
            }) => Some((*net, name.as_str())),
            _ => None,
        })
        .collect();
    let mut nets: FxHashMap<NetId, gate::NetId> = FxHashMap::default();
    for (net, info) in ctx.design.iter_alive_nets() {
        if roles.off_chip_nets.contains(&net) {
            continue;
        }
        let name = flat_name(ctx.name_of(info.name));
        let named = !port_named_pad_nets.contains(&(net, name.as_str()));
        nets.insert(net, netlist.add_net(named.then_some(name.as_str()), None)?);
    }
    let mut sink_nets: FxHashMap<CellPin, _> = FxHashMap::default();
    let mut registers = BTreeMap::new();
    for (&sink, &count) in register_counts {
        let info = ctx.design.net(sink.net);
        let mut feed = nets[&sink.net];
        let mut ports = Vec::with_capacity(count);
        for register in 0..count {
            let name = format!(
                "{}$user{}$next_cycle{register}",
                flat_name(ctx.name_of(info.name)),
                sink.user
            );
            let capture = netlist.add_port(
                &register_port_name(&name, RegisterSide::Capture),
                PortDir::Output,
                None,
            )?;
            netlist.add_assign(netlist.ports()[capture].bits[0], Conn::Net(feed))?;
            let launch = netlist.add_port(
                &register_port_name(&name, RegisterSide::Launch),
                PortDir::Input,
                None,
            )?;
            feed = netlist.add_net(None, None)?;
            netlist.add_assign(feed, Conn::Net(netlist.ports()[launch].bits[0]))?;
            ports.push(RegisterPorts {
                name,
                capture: port_bit(capture),
                launch: port_bit(launch),
            });
        }
        sink_nets.insert(info.users()[sink.user as usize], feed);
        registers.insert(sink, ports);
    }
    let sink_net =
        |pin: CellPin, net: NetId| sink_nets.get(&pin).copied().unwrap_or_else(|| nets[&net]);
    let mut pins: FxHashMap<CellPin, _> = FxHashMap::default();
    for (cell_id, cell) in ctx.design.iter_alive_cells() {
        match &roles.cells[&cell_id] {
            CellRole::Instance(timing) => {
                let type_name = library::liberty_name(ctx, timing, cell);
                let name = flat_name(ctx.name_of(cell.name));
                let inst = netlist.add_instance(&name, cell_types[type_name.as_str()])?;
                tie_unused_table_inputs(ctx, cell, &types[&type_name], &mut netlist, inst)?;
                for (&port, data) in cell.ports() {
                    let Some(net) = data.net() else { continue };
                    let pin = netlist.connect(
                        inst,
                        ctx.name_of(port),
                        Conn::Net(sink_net(CellPin::new(cell_id, port), net)),
                    )?;
                    pins.insert(CellPin::new(cell_id, port), SessionNodeKey::Pin(pin));
                }
            }
            CellRole::Pad(pad) => {
                let port = netlist.add_port(&pad.name, pad.dir, None)?;
                let Some(net) = pad.net else { continue };
                let design_net = sink_net(CellPin::new(cell_id, pad.port), net);
                let port_net = netlist.ports()[port].bits[0];
                match pad.dir {
                    PortDir::Input | PortDir::Inout => {
                        netlist.add_assign(design_net, Conn::Net(port_net))?;
                    }
                    PortDir::Output => netlist.add_assign(port_net, Conn::Net(design_net))?,
                }
                pins.insert(
                    CellPin::new(cell_id, pad.port),
                    SessionNodeKey::PortBit(port_bit(port)),
                );
            }
            CellRole::Constant(level) => {
                for data in cell.ports().values() {
                    let Some(net) = data.net() else { continue };
                    netlist.add_assign(nets[&net], Conn::Const(level.is_high()))?;
                }
            }
            CellRole::OffChip => {}
        }
    }
    Ok(GateDesign {
        netlist,
        pins,
        registers,
    })
}

fn black_boxes(ctx: &Context, roles: &Roles) -> BTreeMap<String, usize> {
    let mut counts = BTreeMap::new();
    for (cell_id, cell) in ctx.design.iter_alive_cells() {
        if let CellRole::Instance(CellTiming::BlackBox) = roles.cells[&cell_id] {
            *counts
                .entry(ctx.name_of(cell.cell_type).to_owned())
                .or_insert(0) += 1;
        }
    }
    counts
}

fn clock_sdc(ctx: &Context, roles: &Roles) -> Result<String, StaBuildError> {
    let mut sdc = String::from("set_units -time ns\n");
    for (net_id, net) in ctx.design.iter_alive_nets() {
        if !is_clock_net(net) {
            continue;
        }
        let driver = net
            .driver()
            .ok_or_else(|| StaBuildError::ClockNetWithoutDriver {
                net: ctx.name_of(net.name).to_owned(),
            })?;
        if roles.off_chip_nets.contains(&net_id) {
            return Err(StaBuildError::ClockNetOffChip {
                net: ctx.name_of(net.name).to_owned(),
            });
        }
        let source = match &roles.cells[&driver.cell] {
            CellRole::Instance(_) => format!(
                "get_pins {{{}/{}}}",
                glob_escape(&flat_name(ctx.cell(driver.cell).name())),
                glob_escape(ctx.name_of(driver.port)),
            ),
            CellRole::Pad(pad) => format!("get_ports {{{}}}", glob_escape(&pad.name)),
            CellRole::Constant(_) => {
                return Err(StaBuildError::ClockNetDrivenByConstant {
                    net: ctx.name_of(net.name).to_owned(),
                });
            }
            CellRole::OffChip => unreachable!("an off-chip cell drives only off-chip nets"),
        };
        writeln!(
            sdc,
            "create_clock -name {{{}}} -period {} [{source}]",
            ctx.name_of(net.name),
            f64::from(net.clock_constraint) / PS_PER_NS,
        )
        .expect("writing to a String cannot fail");
    }
    Ok(sdc)
}

fn next_cycle_sdc(
    ctx: &Context,
    registers: &BTreeMap<NetSink, Vec<RegisterPorts>>,
) -> Result<String, StaBuildError> {
    let mut sdc = String::new();
    if registers.is_empty() {
        return Ok(sdc);
    }
    let clocks: Vec<&str> = ctx
        .design
        .iter_alive_nets()
        .filter(|(_, net)| is_clock_net(net))
        .map(|(_, net)| ctx.name_of(net.name))
        .collect();
    let [clock] = clocks[..] else {
        return Err(StaBuildError::NextCycleClock {
            clocks: clocks.len(),
        });
    };
    for ports in registers.values().flatten() {
        writeln!(
            sdc,
            "set_output_delay -clock {{{clock}}} 0 [get_ports {{{}}}]\nset_input_delay -clock {{{clock}}} 0 [get_ports {{{}}}]",
            glob_escape(&ports.port_name(RegisterSide::Capture)),
            glob_escape(&ports.port_name(RegisterSide::Launch)),
        )
        .expect("writing to a String cannot fail");
    }
    Ok(sdc)
}

fn link_ids(
    ctx: &Context,
    session: &TimingSession,
    roles: Roles,
    gate_pins: FxHashMap<CellPin, SessionNodeKey>,
    registers: &BTreeMap<NetSink, Vec<RegisterPorts>>,
) -> StaIds {
    let node = |key: SessionNodeKey| {
        session
            .node_of_key(key)
            .expect("every connected pin and port is a timing graph node")
    };
    let mut node_pins = vec![None; session.graph().num_nodes()];
    let pins: FxHashMap<CellPin, PinLink> = gate_pins
        .into_iter()
        .map(|(cell_pin, key)| {
            let node = node(key);
            node_pins[node.index()] = Some(cell_pin);
            (cell_pin, PinLink { key, node })
        })
        .collect();
    let arc_by_nodes: FxHashMap<(NodeId, NodeId), usize> = session
        .graph()
        .arcs()
        .iter()
        .enumerate()
        .filter(|(_, arc)| arc.kind.is_net())
        .map(|(index, arc)| ((arc.src, arc.dst), index))
        .collect();
    let mut next_cycle_segments: FxHashMap<NetSink, _> = FxHashMap::default();
    let mut next_cycle_points: FxHashMap<NodeId, _> = FxHashMap::default();
    for (&sink, ports) in registers {
        let net = ctx.design.net(sink.net);
        let driver = net
            .driver()
            .expect("a net with NextCycle registers has a driver");
        let mut from = pins[&driver].key;
        let mut segments = Vec::with_capacity(ports.len() + 1);
        for (register, ports) in (0..).zip(ports) {
            let capture = SessionNodeKey::PortBit(ports.capture);
            let launch = SessionNodeKey::PortBit(ports.launch);
            for (key, side) in [
                (capture, RegisterSide::Capture),
                (launch, RegisterSide::Launch),
            ] {
                let point = NextCyclePoint {
                    sink,
                    register,
                    side,
                };
                next_cycle_points.insert(node(key), point);
            }
            segments.push((from, capture));
            from = launch;
        }
        segments.push((from, pins[&net.users()[sink.user as usize]].key));
        let segments: Vec<SegmentArc> = segments
            .into_iter()
            .map(|(from, to)| SegmentArc {
                from,
                to,
                arc: arc_by_nodes[&(node(from), node(to))],
            })
            .collect();
        next_cycle_segments.insert(sink, segments);
    }
    let mut net_arcs: FxHashMap<NetSink, _> = FxHashMap::default();
    for (net, info, driver) in roles.timed_nets(ctx) {
        let driver_node = pins[&driver].node;
        for (user, sink) in connected_users(info) {
            let net_sink = NetSink { net, user };
            let arc = match next_cycle_segments.get(&net_sink) {
                Some(segments) => segments.last().expect("a cut sink has segments").arc,
                None => arc_by_nodes[&(driver_node, pins[&sink].node)],
            };
            net_arcs.insert(net_sink, arc);
        }
    }
    StaIds {
        pins,
        node_pins,
        net_arcs,
        next_cycle_segments,
        next_cycle_points,
        off_chip_nets: roles.off_chip_nets,
    }
}

fn flat_name(name: &str) -> String {
    escape(name, &['\\', '/'])
}

fn glob_escape(name: &str) -> String {
    escape(name, &['\\', '*', '?', '[', ']', '{', '}'])
}

fn escape(name: &str, special: &[char]) -> String {
    let mut escaped = String::with_capacity(name.len());
    for ch in name.chars() {
        if special.contains(&ch) {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

fn pin_dir(direction: Direction) -> PinDir {
    match direction {
        Direction::Input => PinDir::Input,
        Direction::Output => PinDir::Output,
        Direction::Inout => PinDir::Inout,
        Direction::Internal => PinDir::Other,
    }
}
