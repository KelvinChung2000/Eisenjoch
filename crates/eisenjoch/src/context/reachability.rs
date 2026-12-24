//! Placement validity by routability: a cell on a BEL must reach every sink of
//! the nets it drives, and be reached from the source of each net it reads,
//! over downhill pips with occupancy ignored. A fabric whose resources connect
//! only at specific locations, such as a CGRA macro or a carry chain, rejects
//! a placement here that the router could never complete.

use std::sync::{OnceLock, RwLock};

use rustc_hash::{FxHashMap, FxHashSet};

use super::{Context, PinWireFault};
use crate::chipdb::{BelId, NodeId, RoutingGraph, WireId};
use crate::netlist::{CellPin, PortType};

/// The routability rule of `isBelLocationValid` in the nextpnr FABulous uarch,
/// with each `(source, sink)` search cached. A GND or VCC net starts from every
/// wire tied to its constant, as the routers start it.
#[derive(Default)]
pub struct Reachability {
    hub: OnceLock<Hub>,
    paths: RwLock<FxHashMap<(WireId, WireId), bool>>,
    constants: RwLock<FxHashMap<i32, FxHashSet<WireId>>>,
}

/// One well-connected node. A source that reaches it and a sink that it reaches have a path,
/// which settles most pairs of an island-style fabric without a search of their own.
struct Hub {
    reaches_it: Vec<bool>,
    reached_from_it: Vec<bool>,
}

impl Hub {
    fn new(graph: &RoutingGraph) -> Self {
        let downhill = |node| graph.downhill(node).flat_map(|arcs| arcs.iter());
        let uphill = |node| graph.uphill(node).flat_map(|arcs| arcs.iter());
        let hub = (0..graph.nodes() as u32)
            .map(NodeId::from_raw)
            .max_by_key(|&node| downhill(node).count() * uphill(node).count());
        Self {
            reaches_it: marked(graph, hub, |node| uphill(node).map(|arc| arc.node)),
            reached_from_it: marked(graph, hub, |node| downhill(node).map(|arc| arc.node)),
        }
    }

    fn joins(&self, source: NodeId, sink: NodeId) -> bool {
        self.reaches_it[source.index()] && self.reached_from_it[sink.index()]
    }
}

/// For each node, whether `next` leads to it from `start`.
fn marked<I: Iterator<Item = NodeId>>(
    graph: &RoutingGraph,
    start: Option<NodeId>,
    next: impl Fn(NodeId) -> I,
) -> Vec<bool> {
    let mut marks = vec![false; graph.nodes()];
    let mut stack = Vec::from_iter(start);
    for node in &stack {
        marks[node.index()] = true;
    }
    while let Some(node) = stack.pop() {
        for node in next(node) {
            if !std::mem::replace(&mut marks[node.index()], true) {
                stack.push(node);
            }
        }
    }
    marks
}

impl Reachability {
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether every placed end of each net on the cell bound to `bel` connects
    /// to the cell's pin. True for an empty BEL. Panics when a connected port
    /// has no wire, a netlist and chipdb mismatch the packer rejects earlier.
    pub fn is_valid(&self, ctx: &Context, bel: BelId) -> bool {
        let Some(cell) = ctx.bel(bel).bound_cell().map(|cell| cell.id()) else {
            return true;
        };
        ctx.design
            .cell(cell)
            .ports()
            .iter()
            .filter_map(|(&port, data)| Some((port, data.port_type(), data.net()?)))
            .all(|(port, port_type, net)| {
                let pin = || {
                    pin_wire(ctx, CellPin { cell, port })
                        .expect("the cell is bound, so its pin has a wire")
                };
                let net = ctx.design.net(net);
                match port_type {
                    PortType::In => net
                        .driver()
                        .and_then(|driver| pin_wire(ctx, driver))
                        .is_none_or(|source| self.has_path(ctx, source, pin())),
                    PortType::Out => net
                        .users()
                        .iter()
                        .filter(|user| user.is_connected())
                        .filter_map(|&user| pin_wire(ctx, user))
                        .all(|sink| self.has_path(ctx, pin(), sink)),
                    PortType::InOut => true,
                }
            })
    }

    fn has_path(&self, ctx: &Context, source: WireId, sink: WireId) -> bool {
        match ctx.chipdb().wire_info(source).const_value {
            0 => self.has_signal_path(ctx, source, sink),
            constant => self.constant_reaches(ctx, constant, sink),
        }
    }

    fn constant_reaches(&self, ctx: &Context, constant: i32, sink: WireId) -> bool {
        let cached = self
            .constants
            .read()
            .expect("no path search panicked")
            .get(&constant)
            .map(|reached| reached.contains(&sink));
        cached.unwrap_or_else(|| {
            let chipdb = ctx.chipdb();
            let tied = chipdb
                .wires()
                .filter(|&wire| chipdb.wire_info(wire).const_value == constant)
                .map(|wire| chipdb.canonical_wire(wire));
            let reached = closure(ctx, tied);
            let found = reached.contains(&sink);
            self.constants
                .write()
                .expect("no path search panicked")
                .insert(constant, reached);
            found
        })
    }

    fn has_signal_path(&self, ctx: &Context, source: WireId, sink: WireId) -> bool {
        let graph = ctx.chipdb().routing_graph();
        let hub = self.hub.get_or_init(|| Hub::new(graph));
        if hub.joins(graph.node(source), graph.node(sink)) {
            return true;
        }
        let cached = self
            .paths
            .read()
            .expect("no path search panicked")
            .get(&(source, sink))
            .copied();
        cached.unwrap_or_else(|| {
            let found = search(ctx, source, sink);
            self.paths
                .write()
                .expect("no path search panicked")
                .insert((source, sink), found);
            found
        })
    }
}

/// The wire of a placed cell pin; `None` while the cell is unplaced.
fn pin_wire(ctx: &Context, pin: CellPin) -> Option<WireId> {
    match ctx.cell_pin_wire(pin) {
        Ok(wire) => Some(wire),
        Err(PinWireFault::Unplaced) => None,
        Err(PinWireFault::NoWire) => panic!(
            "cell {} port {} has no wire on its BEL",
            ctx.name_of(ctx.design.cell(pin.cell).name),
            ctx.name_of(pin.port)
        ),
    }
}

fn closure(ctx: &Context, sources: impl Iterator<Item = WireId>) -> FxHashSet<WireId> {
    let graph = ctx.chipdb().routing_graph();
    let mut stack: Vec<WireId> = sources.collect();
    let mut visited: FxHashSet<WireId> = stack.iter().copied().collect();
    while let Some(wire) = stack.pop() {
        for arc in graph.downhill_of(wire) {
            let next = graph.wire(arc.node);
            if visited.insert(next) {
                stack.push(next);
            }
        }
    }
    visited
}

fn search(ctx: &Context, source: WireId, sink: WireId) -> bool {
    let graph = ctx.chipdb().routing_graph();
    let mut stack = vec![source];
    let mut visited = FxHashSet::from_iter([source]);
    while let Some(wire) = stack.pop() {
        if wire == sink {
            return true;
        }
        for arc in graph.downhill_of(wire) {
            let next = graph.wire(arc.node);
            if visited.insert(next) {
                stack.push(next);
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use rstest::rstest;

    use super::*;
    use crate::chipdb::ChipDb;

    #[rstest]
    #[case::island_style("fabulous.bin")]
    #[case::macro_fabric("fabulous_cgra.bin")]
    fn each_pin_pair_has_a_path_when_a_search_finds_one(#[case] chipdb: &str) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(chipdb);
        let ctx = Context::new(ChipDb::load(&path).expect("the chipdb loads"));
        let chipdb = ctx.chipdb();
        let pins: BTreeSet<WireId> = chipdb
            .bels()
            .flat_map(|bel| {
                let pins = chipdb.bel_info(bel).pins.get();
                pins.iter()
                    .map(move |pin| WireId::new(bel.tile(), pin.wire()))
            })
            .map(|wire| chipdb.canonical_wire(wire))
            .collect();
        let sample = |count| pins.iter().copied().step_by(pins.len().div_ceil(count));
        let rule = Reachability::new();
        let mut verdicts = [0, 0];
        for source in sample(16) {
            let reached = closure(&ctx, std::iter::once(source));
            for sink in sample(200) {
                let expected = reached.contains(&sink);
                assert_eq!(rule.has_signal_path(&ctx, source, sink), expected);
                verdicts[usize::from(expected)] += 1;
            }
        }
        assert!(verdicts.iter().all(|&count| count > 0), "{verdicts:?}");
    }
}
