use std::collections::{BTreeMap, BTreeSet};

use rustc_hash::FxHashMap;
use rusteda_core::liberty::{Cell, Direction, Library, Pin, Table, TimingArc, Units};
use ruststa::engine::delay::annotate::DelayAnnotations;
use ruststa::engine::incr::SessionNodeKey;

use super::back_annotation::{IopathDelay, TimingCheck};
use super::interconnect::DelayBounds;
use super::role::{CellRole, CellTiming, Roles};
use super::{StaBuildError, PS_IN_NS};
use crate::chipdb::{CellPinRegArcPod, ChipDb, SpeedGradePod};
use crate::common::{ClockEdge, DelayT, IdString};
use crate::context::Context;
use crate::netlist::{CellInfo, CellPin, NetId, PortType};

#[derive(Debug, Clone, Copy)]
pub(super) struct TypePort {
    pub id: IdString,
    pub dir: PortType,
}

#[derive(Debug, Clone, Copy)]
enum DelayArcKind {
    Combinational,
    Launch(ClockEdge),
}

#[derive(Debug, Clone, Copy)]
struct DelayArc {
    from: TypePort,
    to: TypePort,
    kind: DelayArcKind,
    bounds: DelayBounds,
}

#[derive(Debug, Clone, Copy)]
struct CheckArc {
    data: IdString,
    clock: IdString,
    edge: ClockEdge,
    setup_ps: DelayT,
    hold_ps: DelayT,
}

#[derive(Debug)]
pub(super) struct CellType {
    pub timing: CellTiming,
    pub ports: BTreeMap<String, TypePort>,
    delay_arcs: Vec<DelayArc>,
    checks: Vec<CheckArc>,
}

/// The liberty cell `cell` instantiates: its own for a timed region plug, whose arcs are
/// per instance, else its netlist type.
pub(super) fn liberty_name(ctx: &Context, timing: &CellTiming, cell: &CellInfo) -> String {
    match timing {
        CellTiming::Plug => format!(
            "{}$plug${}",
            ctx.name_of(cell.cell_type),
            ctx.name_of(cell.name)
        ),
        CellTiming::SpeedGrade { types } => {
            let types: Vec<String> = types.iter().map(usize::to_string).collect();
            format!("{}$timing${}", ctx.name_of(cell.cell_type), types.join("$"))
        }
        CellTiming::BlackBox => ctx.name_of(cell.cell_type).to_owned(),
    }
}

pub(super) fn cell_types(
    ctx: &Context,
    speed_grade: &SpeedGradePod,
    roles: &Roles,
) -> Result<BTreeMap<String, CellType>, StaBuildError> {
    let mut types: BTreeMap<String, CellType> = BTreeMap::new();
    for (cell_id, cell) in ctx.design.iter_alive_cells() {
        let CellRole::Instance(timing) = &roles.cells[&cell_id] else {
            continue;
        };
        let type_name = liberty_name(ctx, timing, cell);
        let cell_type = types.entry(type_name.clone()).or_insert_with(|| CellType {
            timing: timing.clone(),
            ports: BTreeMap::new(),
            delay_arcs: Vec::new(),
            checks: Vec::new(),
        });
        for (&port, data) in cell.ports() {
            let port_name = ctx.name_of(port);
            let declared = *cell_type
                .ports
                .entry(port_name.to_owned())
                .or_insert_with(|| TypePort {
                    id: port,
                    dir: data.port_type(),
                });
            if declared.dir != data.port_type() {
                return Err(StaBuildError::PortTypeConflict {
                    cell_type: type_name,
                    port: port_name.to_owned(),
                    first: declared.dir,
                    second: data.port_type(),
                });
            }
        }
    }
    for cell_type in types.values_mut() {
        declare_clock_pins(ctx, speed_grade, cell_type);
        cell_type.delay_arcs = delay_arcs(ctx, speed_grade, cell_type);
        cell_type.checks = checks(ctx, speed_grade, cell_type);
    }
    for (_, cell) in ctx.design.iter_alive_cells() {
        if let Some(plug) = cell.plug().filter(|plug| !plug.arcs.is_empty()) {
            let cell_type = types
                .get_mut(&liberty_name(ctx, &CellTiming::Plug, cell))
                .expect("every timed plug has its own liberty cell");
            cell_type.delay_arcs = plug
                .arcs
                .iter()
                .map(|arc| DelayArc {
                    from: cell_type.ports[ctx.name_of(arc.from)],
                    to: cell_type.ports[ctx.name_of(arc.to)],
                    kind: DelayArcKind::Combinational,
                    bounds: DelayBounds {
                        early_ps: arc.delay.min_delay,
                        late_ps: arc.delay.max_delay,
                    },
                })
                .collect();
        }
    }
    Ok(types)
}

pub(super) fn register_clock_nets(
    ctx: &Context,
    speed_grade: &SpeedGradePod,
    roles: &Roles,
) -> BTreeSet<NetId> {
    let toggles = |net: &NetId| {
        let driver = ctx.design.net(*net).driver();
        !driver.is_some_and(|pin| matches!(roles.cells[&pin.cell], CellRole::Constant(_)))
    };
    let mut nets = BTreeSet::new();
    for (&cell_id, role) in &roles.cells {
        let CellRole::Instance(CellTiming::SpeedGrade { types }) = role else {
            continue;
        };
        let cell = ctx.design.cell(cell_id);
        for (&id, port) in cell.ports() {
            let port = TypePort {
                id,
                dir: port.port_type(),
            };
            let clocks = register_arcs(ctx, speed_grade, types, &port)
                .map(|(_, _, pod)| IdString(ChipDb::reg_arc_info(pod).clock_port));
            nets.extend(
                clocks
                    .filter_map(|clock| cell.port_net(clock))
                    .filter(toggles),
            );
        }
    }
    nets
}

pub(super) fn iopaths(ctx: &Context, cell_type: &CellType) -> Vec<IopathDelay> {
    cell_type
        .delay_arcs
        .iter()
        .map(|arc| IopathDelay {
            from: ctx.name_of(arc.from.id).to_owned(),
            to: ctx.name_of(arc.to.id).to_owned(),
            launch_edge: match arc.kind {
                DelayArcKind::Combinational => None,
                DelayArcKind::Launch(edge) => Some(edge),
            },
            delay: arc.bounds,
        })
        .collect()
}

pub(super) fn timing_checks(ctx: &Context, cell_type: &CellType) -> Vec<TimingCheck> {
    let checks = cell_type.checks.iter().map(|check| TimingCheck {
        data: ctx.name_of(check.data).to_owned(),
        clock: ctx.name_of(check.clock).to_owned(),
        edge: check.edge,
        setup_ps: check.setup_ps,
        hold_ps: check.hold_ps,
    });
    checks.collect()
}

fn declare_clock_pins(ctx: &Context, speed_grade: &SpeedGradePod, cell_type: &mut CellType) {
    let CellTiming::SpeedGrade { types } = &cell_type.timing else {
        return;
    };
    let clocks: Vec<IdString> = cell_type
        .ports
        .values()
        .flat_map(|port| register_arcs(ctx, speed_grade, types, port))
        .map(|(_, _, pod)| IdString(ChipDb::reg_arc_info(pod).clock_port))
        .collect();
    for clock in clocks {
        cell_type
            .ports
            .entry(ctx.name_of(clock).to_owned())
            .or_insert(TypePort {
                id: clock,
                dir: PortType::In,
            });
    }
}

/// Arcs of several cell types between the same pins are parallel, so they become one arc with
/// the bounds of all.
fn delay_arcs(ctx: &Context, speed_grade: &SpeedGradePod, cell_type: &CellType) -> Vec<DelayArc> {
    let CellTiming::SpeedGrade { types } = &cell_type.timing else {
        return Vec::new();
    };
    let chipdb = ctx.chipdb();
    let ports = || cell_type.ports.values();
    let outputs = ports().filter(|port| matches!(port.dir, PortType::Out | PortType::InOut));
    let mut arcs = Vec::new();
    for &output in outputs {
        for &input in ports().filter(|port| port.dir == PortType::In) {
            let (from, to) = (input.id.index(), output.id.index());
            let delays = types
                .iter()
                .filter_map(|&type_idx| chipdb.cell_comb_timing(speed_grade, type_idx, from, to));
            if let Some(bounds) = delays.map(DelayBounds::of).reduce(parallel) {
                arcs.push(DelayArc {
                    from: input,
                    to: output,
                    kind: DelayArcKind::Combinational,
                    bounds,
                });
            }
        }
        let mut launches: BTreeMap<(&str, bool), DelayArc> = BTreeMap::new();
        for (clock, edge, pod) in register_arcs(ctx, speed_grade, types, &output) {
            let bounds = DelayBounds::of(ChipDb::reg_arc_clock_to_q(pod));
            launches
                .entry((clock, edge == ClockEdge::Falling))
                .and_modify(|arc| arc.bounds = parallel(arc.bounds, bounds))
                .or_insert_with(|| DelayArc {
                    from: cell_type.ports[clock],
                    to: output,
                    kind: DelayArcKind::Launch(edge),
                    bounds,
                });
        }
        arcs.extend(launches.into_values());
    }
    arcs
}

fn parallel(a: DelayBounds, b: DelayBounds) -> DelayBounds {
    DelayBounds {
        early_ps: a.early_ps.min(b.early_ps),
        late_ps: a.late_ps.max(b.late_ps),
    }
}

/// Several cell types can check one input against one clock edge. The strictest value holds.
fn checks(ctx: &Context, speed_grade: &SpeedGradePod, cell_type: &CellType) -> Vec<CheckArc> {
    let CellTiming::SpeedGrade { types } = &cell_type.timing else {
        return Vec::new();
    };
    let ports = cell_type.ports.values();
    let mut found = Vec::new();
    for input in ports.filter(|port| port.dir == PortType::In) {
        let mut checks: BTreeMap<(&str, bool), CheckArc> = BTreeMap::new();
        for (clock, edge, pod) in register_arcs(ctx, speed_grade, types, input) {
            let info = ChipDb::reg_arc_info(pod);
            let (setup_ps, hold_ps) = (info.setup.max_delay, info.hold.max_delay);
            checks
                .entry((clock, edge == ClockEdge::Falling))
                .and_modify(|check| {
                    check.setup_ps = check.setup_ps.max(setup_ps);
                    check.hold_ps = check.hold_ps.max(hold_ps);
                })
                .or_insert(CheckArc {
                    data: input.id,
                    clock: IdString(info.clock_port),
                    edge,
                    setup_ps,
                    hold_ps,
                });
        }
        found.extend(checks.into_values());
    }
    found
}

pub(super) fn cell_delay_annotations(
    ctx: &Context,
    roles: &Roles,
    types: &BTreeMap<String, CellType>,
    pins: &FxHashMap<CellPin, SessionNodeKey>,
) -> DelayAnnotations<SessionNodeKey> {
    let mut annotations = DelayAnnotations::new();
    for (cell_id, cell) in ctx.design.iter_alive_cells() {
        let CellRole::Instance(timing) = &roles.cells[&cell_id] else {
            continue;
        };
        for arc in &types[&liberty_name(ctx, timing, cell)].delay_arcs {
            let ends = (
                pins.get(&CellPin::new(cell_id, arc.from.id)),
                pins.get(&CellPin::new(cell_id, arc.to.id)),
            );
            if let (Some(&from), Some(&to)) = ends {
                annotations.insert(from, to, arc.bounds.arc_delays());
            }
        }
    }
    annotations
}

pub(super) fn library(ctx: &Context, types: &BTreeMap<String, CellType>) -> Library {
    let cells = types
        .iter()
        .map(|(name, cell_type)| liberty_cell(ctx, name, cell_type))
        .collect();
    let mut units = Units::default();
    units.time.scale = PS_IN_NS;
    Library {
        name: String::from("eisenjoch"),
        time_unit_ns: PS_IN_NS,
        cap_unit_pf: 1.0,
        units,
        cells,
        ..Library::default()
    }
}

fn liberty_cell(ctx: &Context, name: &str, cell_type: &CellType) -> Cell {
    let pins = cell_type
        .ports
        .iter()
        .map(|(pin_name, port)| {
            let arcs = match port.dir {
                PortType::In => check_arcs(ctx, cell_type, port),
                PortType::Out | PortType::InOut => cell_type
                    .delay_arcs
                    .iter()
                    .filter(|arc| arc.to.id == port.id)
                    .map(|arc| delay_arc(ctx, arc))
                    .collect(),
            };
            Pin {
                name: pin_name.clone(),
                direction: direction(port.dir),
                arcs,
                ..Pin::default()
            }
        })
        .collect();
    Cell {
        name: name.to_owned(),
        pins,
        ..Cell::default()
    }
}

fn delay_arc(ctx: &Context, arc: &DelayArc) -> TimingArc {
    let (timing_sense, timing_type) = match arc.kind {
        DelayArcKind::Combinational => (
            Some(String::from("non_unate")),
            String::from("combinational"),
        ),
        DelayArcKind::Launch(edge) => (None, format!("{}_edge", edge_name(edge))),
    };
    TimingArc {
        related_pin: ctx.name_of(arc.from.id).to_owned(),
        timing_sense,
        timing_type,
        cell_rise: Some(scalar(arc.bounds.late_ps)),
        cell_fall: Some(scalar(arc.bounds.late_ps)),
        rise_transition: Some(scalar(0)),
        fall_transition: Some(scalar(0)),
        ..TimingArc::default()
    }
}

fn check_arcs(ctx: &Context, cell_type: &CellType, input: &TypePort) -> Vec<TimingArc> {
    let checks = cell_type.checks.iter();
    let checks = checks.filter(|check| check.data == input.id);
    let arcs = checks.flat_map(|check| {
        [("setup", check.setup_ps), ("hold", check.hold_ps)].map(|(kind, value)| {
            let constraint = Some(scalar(value));
            TimingArc {
                related_pin: ctx.name_of(check.clock).to_owned(),
                timing_type: format!("{kind}_{}", edge_name(check.edge)),
                rise_constraint: constraint.clone(),
                fall_constraint: constraint,
                ..TimingArc::default()
            }
        })
    });
    arcs.collect()
}

fn register_arcs<'a>(
    ctx: &'a Context,
    speed_grade: &'a SpeedGradePod,
    types: &'a [usize],
    port: &TypePort,
) -> impl Iterator<Item = (&'a str, ClockEdge, &'a CellPinRegArcPod)> + 'a {
    let port = port.id.index();
    types
        .iter()
        .filter_map(move |&type_idx| ctx.chipdb().cell_reg_arcs(speed_grade, type_idx, port))
        .flatten()
        .map(|pod| {
            let info = ChipDb::reg_arc_info(pod);
            (ctx.name_of(IdString(info.clock_port)), info.edge, pod)
        })
}

fn scalar(value: DelayT) -> Table {
    Table {
        values: vec![f64::from(value)],
        ..Table::default()
    }
}

fn edge_name(edge: ClockEdge) -> &'static str {
    match edge {
        ClockEdge::Rising => "rising",
        ClockEdge::Falling => "falling",
    }
}

fn direction(dir: PortType) -> Direction {
    match dir {
        PortType::In => Direction::Input,
        PortType::Out => Direction::Output,
        PortType::InOut => Direction::Inout,
    }
}
