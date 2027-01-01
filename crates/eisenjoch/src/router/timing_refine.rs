//! Post-route timing refinement for a combinational design between port buffers.

use crate::{
    chipdb::{DeviceMap, PipArc, PipId, WireId},
    common::DelayT,
    context::{Context, PinWireFault},
    netlist::{CellId, NetId, PortType},
    router::{
        net::{
            apply_route_plan, collect_sink_wires, is_taken, resolve_source_wire, unroute_net,
            RoutePlan, SinkRoute,
        },
        search::astar::{astar_search, AStarOptions, PathCost, PathCostModel, VisitBudget},
        validate::validate_all_routed,
    },
};
use anyhow::{bail, ensure, Context as _, Result};
use std::collections::{HashMap, VecDeque};

const REFINE_VISIT_LIMIT: usize = 20_000;

/// A constant driver launches no input-to-output timing path.
fn is_constant_driver(ctx: &Context, cell: CellId) -> bool {
    let cell_type = ctx.cell(cell).cell_type_id();
    ctx.device().constant(cell_type).is_some()
}

fn topological_cells(ctx: &Context) -> Result<Vec<CellId>> {
    let cells: Vec<_> = ctx.design.iter_alive_cells().map(|(id, _)| id).collect();
    let mut incoming: HashMap<CellId, usize> = HashMap::with_capacity(cells.len());
    let mut dependents = HashMap::<CellId, Vec<_>>::new();
    for &id in &cells {
        let cell = ctx.cell(id);
        let drivers = cell
            .ports()
            .filter(|pin| cell.port_type(pin.port) == Some(PortType::In))
            .filter_map(|pin| ctx.net(cell.port_net(pin.port)?).driver_cell_port());
        let mut count = 0;
        for driver in drivers {
            count += 1;
            dependents.entry(driver.cell).or_default().push(id);
        }
        incoming.insert(id, count);
    }
    let mut ready: VecDeque<_> = cells
        .iter()
        .copied()
        .filter(|id| incoming[id] == 0)
        .collect();
    let mut sorted = Vec::with_capacity(cells.len());
    while let Some(id) = ready.pop_front() {
        sorted.push(id);
        for sink in dependents.remove(&id).unwrap_or_default() {
            let remaining = incoming
                .get_mut(&sink)
                .expect("a dependent is a cell of the design");
            *remaining -= 1;
            if *remaining == 0 {
                ready.push_back(sink);
            }
        }
    }
    ensure!(
        sorted.len() == cells.len(),
        "combinational loop in timing refinement"
    );
    Ok(sorted)
}

#[derive(Clone, Copy, Default)]
struct Arrival {
    logic: i64,
    route: i64,
}

impl Arrival {
    fn total(self) -> i64 {
        self.logic + self.route
    }
}

struct Arc {
    driver: CellId,
    sink: CellId,
    net: NetId,
    delay: i64,
}

fn analyse(ctx: &Context) -> Result<(Arrival, Vec<NetId>)> {
    let db = ctx.chipdb();
    let speed = ctx.speed_grade().context("missing chipdb speed grade")?;
    let mut arrivals = HashMap::<CellId, Option<Arrival>>::new();
    let mut arcs = Vec::new();
    let mut outputs = Vec::new();

    for id in topological_cells(ctx)? {
        let cell = ctx.cell(id);
        let is_pad = Some(cell.cell_type_id()) == ctx.device().port_buffer();
        let timing = if is_pad || is_constant_driver(ctx, id) {
            None
        } else if ctx.device().is_register(cell.cell_type_id()) {
            bail!("unsupported register {}", cell.cell_type());
        } else {
            let index = db.cell_timing_index(speed, cell.cell_type_id().index());
            Some(index.with_context(|| format!("no timing for cell type {}", cell.cell_type()))?)
        };
        let mut ports = cell.ports().map(|pin| pin.port);
        let output = ports.find(|&port| cell.port_type(port) == Some(PortType::Out));
        let mut best = (is_pad
            && cell.ports().any(|pin| {
                cell.port_type(pin.port) == Some(PortType::Out) && cell.port_net(pin.port).is_some()
            }))
        .then(Arrival::default);
        for pin in cell.ports() {
            let port = pin.port;
            if cell.port_type(port) != Some(PortType::In) {
                continue;
            }
            let Some(net) = cell.port_net(port) else {
                continue;
            };
            let driver = ctx
                .net(net)
                .driver_cell_port()
                .context("input net without driver")?;
            if is_constant_driver(ctx, driver.cell) {
                continue;
            }
            let Some(mut at) = arrivals
                .get(&driver.cell)
                .copied()
                .context("combinational loop")?
            else {
                continue;
            };
            let base = at.total();
            let src = resolve_source_wire(ctx, net)?.context("missing driver wire")?;
            let sink = match ctx.cell_pin_wire(pin) {
                Ok(wire) => wire,
                Err(PinWireFault::Unplaced) => panic!("timed cell {} is not placed", cell.name()),
                Err(PinWireFault::NoWire) => bail!("missing sink wire"),
            };
            at.route += tree_path_delay(ctx, net, src, sink).context("missing route parent")?;
            if let Some(index) = timing {
                let output = output.context("a timed cell has no output")?;
                let delay = db
                    .cell_delay(speed, index, port.index(), output.index())
                    .with_context(|| format!("cell {} has no combinational arc", cell.name()))?;
                at.logic += i64::from(delay.max_delay());
            } else if is_pad && port == ctx.id("I") {
                outputs.push(id);
            }
            arcs.push(Arc {
                driver: driver.cell,
                sink: id,
                net,
                delay: at.total() - base,
            });
            if best.is_none_or(|b| at.total() > b.total()) {
                best = Some(at);
            }
        }
        arrivals.insert(id, best);
    }

    let worst = outputs
        .iter()
        .filter_map(|id| arrivals[id])
        .max_by_key(|a| a.total())
        .context("no timed output pads")?;
    let mut remaining: HashMap<CellId, _> = outputs.into_iter().map(|id| (id, 0)).collect();
    let mut scores: HashMap<NetId, _> = HashMap::new();
    for arc in arcs.into_iter().rev() {
        let Some(&tail) = remaining.get(&arc.sink) else {
            continue;
        };
        let tail = tail + arc.delay;
        let through = arrivals[&arc.driver]
            .expect("a timed arc has a driver that launches a path")
            .total()
            + tail;
        remaining
            .entry(arc.driver)
            .and_modify(|v| *v = (*v).max(tail))
            .or_insert(tail);
        scores
            .entry(arc.net)
            .and_modify(|v: &mut i64| *v = (*v).max(through))
            .or_insert(through);
    }
    let mut nets: Vec<_> = scores.keys().copied().collect();
    nets.sort_by(|&a, &b| {
        scores[&b]
            .cmp(&scores[&a])
            .then_with(|| ctx.net(a).name().cmp(ctx.net(b).name()))
    });
    Ok((worst, nets))
}

fn pip_and_wire_delay(ctx: &Context, pip: PipId) -> DelayT {
    let driven = ctx.wire(ctx.chipdb().pip_dst_wire(pip));
    ctx.pip_max_delay(pip) + driven.delay().max_delay()
}

/// The delay of the branch from `source` to `sink` in `net`'s tree, or `None` if it starts
/// elsewhere.
fn tree_path_delay(ctx: &Context, net: NetId, source: WireId, sink: WireId) -> Option<i64> {
    let mut wire = sink;
    let mut delay = 0;
    while wire != source {
        let pip = ctx.net(net).wires()[&wire].pip?;
        delay += i64::from(pip_and_wire_delay(ctx, pip));
        wire = ctx.chipdb().pip_src_wire(pip);
    }
    Some(delay)
}

struct DelayModel(NetId);

impl PathCostModel for DelayModel {
    fn pip_cost(&self, ctx: &Context, arc: &PipArc) -> DelayT {
        pip_and_wire_delay(ctx, arc.pip)
    }

    fn heuristic(&self, _: &Context, _: WireId, _: WireId) -> PathCost {
        0
    }

    fn is_blocked(&self, ctx: &Context, wire: WireId) -> bool {
        is_taken(ctx, wire, self.0)
    }
}

/// Reroutes `net` over the wires that are free without it. Keeps its old tree if a sink is not
/// reached, a sink is slower or no sink is faster.
fn shorten(ctx: &mut Context, net: NetId) -> bool {
    let source_wire = resolve_source_wire(ctx, net)
        .ok()
        .flatten()
        .expect("validate_all_routed found the driver wire");
    let sinks = collect_sink_wires(ctx, net).expect("validate_all_routed found every sink wire");
    let sink_count = sinks.len();
    let old = RoutePlan {
        net,
        source_wire,
        sink_routes: ctx
            .net(net)
            .wires()
            .values()
            .filter_map(|w| w.pip)
            .map(|pip| SinkRoute {
                sink_wire: ctx.chipdb().pip_dst_wire(pip),
                pips: vec![pip],
            })
            .collect(),
    };
    let model = DelayModel(net);
    let old_delays: Vec<_> = sinks
        .iter()
        .map(|&sink| {
            tree_path_delay(ctx, net, source_wire, sink)
                .expect("validate_all_routed connected every sink to the driver")
        })
        .collect();
    unroute_net(ctx, net);
    let sources = [source_wire].into_iter().collect();
    let options = AStarOptions {
        visit_limit: VisitBudget::Limit(REFINE_VISIT_LIMIT),
        ..AStarOptions::default()
    };
    let mut improved = false;
    let mut parents = DeviceMap::default();
    let mut candidate = Vec::new();
    for (sink, before) in sinks.into_iter().zip(old_delays) {
        let Some(pips) = astar_search(ctx, &model, &sources, sink, &options).path else {
            break;
        };
        let after: i64 = pips
            .iter()
            .map(|&pip| i64::from(pip_and_wire_delay(ctx, pip)))
            .sum();
        let slower = after > before;
        if slower || forks_existing_tree(ctx, &mut parents, &pips) {
            break;
        }
        improved |= after < before;
        candidate.push(SinkRoute {
            sink_wire: sink,
            pips,
        });
    }
    if candidate.len() == sink_count && improved {
        let plan = RoutePlan {
            net,
            source_wire,
            sink_routes: candidate,
        };
        if apply_route_plan(ctx, &plan).is_ok() {
            return true;
        }
    }
    apply_route_plan(ctx, &old).expect("the wires of the old tree are free again");
    false
}

/// Records each pip as its destination wire's parent.
fn forks_existing_tree(
    ctx: &Context,
    parents: &mut DeviceMap<WireId, PipId>,
    pips: &[PipId],
) -> bool {
    pips.iter().any(|&p| {
        parents
            .insert(ctx.chipdb().pip_dst_wire(p), p)
            .is_some_and(|old| old != p)
    })
}

/// Modeled timing after a route-refinement pass. Pass zero describes the input.
#[derive(Debug, Clone, Copy)]
pub struct TimingPass {
    pub shortened_nets: usize,
    pub logic_ps: i64,
    pub route_ps: i64,
}

impl TimingPass {
    pub fn total_ps(self) -> i64 {
        self.logic_ps + self.route_ps
    }
}

/// Shorten routed net trees in descending path criticality without moving any BELs.
/// This model covers combinational data paths between port buffers.
pub fn refine(ctx: &mut Context, passes: usize) -> Result<Vec<TimingPass>> {
    validate_all_routed(ctx)?;
    let (mut worst, mut nets) = analyse(ctx)?;
    let report = |shortened_nets, at: Arrival| TimingPass {
        shortened_nets,
        logic_ps: at.logic,
        route_ps: at.route,
    };
    let mut results = vec![report(0, worst)];
    for _ in 0..passes {
        let changed = nets.into_iter().filter(|&net| shorten(ctx, net)).count();
        validate_all_routed(ctx)?;
        let (revised, candidates) = analyse(ctx)?;
        ensure!(revised.total() <= worst.total(), "modeled timing worsened");
        (worst, nets) = (revised, candidates);
        results.push(report(changed, worst));
        if changed == 0 {
            break;
        }
    }
    Ok(results)
}
