//! Placement validity by routability: a cell on a BEL must reach every sink of
//! the nets it drives, and be reached from the source of each net it reads,
//! over downhill pips with occupancy ignored. A fabric whose resources connect
//! only at specific locations, such as a CGRA macro or a carry chain, rejects
//! a placement here that the router could never complete.

use std::hash::Hash;
use std::sync::{OnceLock, RwLock};

use rustc_hash::{FxHashMap, FxHashSet};

use super::{Context, PinWireFault};
use crate::chipdb::{BelId, Direction, EveryArc, NodeId, RoutingGraph, WireId};
use crate::netlist::{CellPin, PortType};

/// The routability rule of `isBelLocationValid`, with each `(source, sink)` search cached. A GND or VCC net starts from every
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
        let downhill = |node| graph.expand(Direction::Downhill, node, &EveryArc);
        let uphill = |node| graph.expand(Direction::Uphill, node, &EveryArc);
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
                let net = ctx.net(net);
                match port_type {
                    PortType::In => net
                        .driver()
                        .and_then(|driver| pin_wire(ctx, driver))
                        .is_none_or(|source| self.has_path(ctx, source, pin())),
                    PortType::Out => net
                        .connected_users()
                        .filter_map(|user| pin_wire(ctx, user))
                        .all(|sink| self.has_path(ctx, pin(), sink)),
                    PortType::InOut => true,
                }
            })
    }

    fn has_path(&self, ctx: &Context, source: WireId, sink: WireId) -> bool {
        match ctx.chipdb().wire_constant(source) {
            0 => self.has_signal_path(ctx, source, sink),
            constant => self.constant_reaches(ctx, constant, sink),
        }
    }

    fn constant_reaches(&self, ctx: &Context, constant: i32, sink: WireId) -> bool {
        let chipdb = ctx.chipdb();
        let reached_from_constant = || {
            let tied = chipdb
                .wires()
                .filter(|&wire| chipdb.wire_constant(wire) == constant)
                .map(|wire| chipdb.canonical_wire(wire));
            downhill_of(ctx, tied).collect()
        };
        cached(
            &self.constants,
            constant,
            reached_from_constant,
            |reached: &FxHashSet<WireId>| reached.contains(&sink),
        )
    }

    fn has_signal_path(&self, ctx: &Context, source: WireId, sink: WireId) -> bool {
        let graph = ctx.chipdb().routing_graph();
        let hub = self.hub.get_or_init(|| Hub::new(graph));
        if hub.joins(graph.node(source), graph.node(sink)) {
            return true;
        }
        let search = || downhill_of(ctx, [source]).any(|wire| wire == sink);
        cached(&self.paths, (source, sink), search, |&found| found)
    }
}

/// `read` of the value `cache` holds for `key`, which `compute` gives on the first use.
fn cached<K: Eq + Hash, V, R>(
    cache: &RwLock<FxHashMap<K, V>>,
    key: K,
    compute: impl FnOnce() -> V,
    read: impl Fn(&V) -> R,
) -> R {
    let known = cache
        .read()
        .expect("no path search panicked")
        .get(&key)
        .map(&read);
    known.unwrap_or_else(|| {
        let value = compute();
        let result = read(&value);
        cache
            .write()
            .expect("no path search panicked")
            .insert(key, value);
        result
    })
}

/// The wire of a placed cell pin; `None` while the cell is unplaced.
fn pin_wire(ctx: &Context, pin: CellPin) -> Option<WireId> {
    match ctx.cell_pin_wire(pin) {
        Ok(wire) => Some(wire),
        Err(PinWireFault::Unplaced) => None,
        Err(PinWireFault::NoWire) => panic!(
            "cell {} port {} has no wire on its BEL",
            ctx.cell(pin.cell).name(),
            ctx.name_of(pin.port)
        ),
    }
}

/// `sources` and every wire downhill of them, each once.
fn downhill_of(
    ctx: &Context,
    sources: impl IntoIterator<Item = WireId>,
) -> impl Iterator<Item = WireId> + '_ {
    let graph = ctx.chipdb().routing_graph();
    let mut stack: Vec<WireId> = sources.into_iter().collect();
    let mut visited: FxHashSet<WireId> = stack.iter().copied().collect();
    std::iter::from_fn(move || {
        let wire = stack.pop()?;
        for arc in graph.expand(Direction::Downhill, graph.node(wire), &EveryArc) {
            let next = graph.wire(arc.node);
            if visited.insert(next) {
                stack.push(next);
            }
        }
        Some(wire)
    })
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
                let pins = chipdb.bel_pins(bel);
                pins.iter()
                    .map(move |pin| WireId::new(bel.tile(), pin.wire()))
            })
            .map(|wire| chipdb.canonical_wire(wire))
            .collect();
        let sample = |count| pins.iter().copied().step_by(pins.len().div_ceil(count));
        let rule = Reachability::new();
        let mut verdicts = [0, 0];
        for source in sample(16) {
            let reached: BTreeSet<WireId> = downhill_of(&ctx, [source]).collect();
            for sink in sample(200) {
                let expected = reached.contains(&sink);
                assert_eq!(rule.has_signal_path(&ctx, source, sink), expected);
                verdicts[usize::from(expected)] += 1;
            }
        }
        assert!(verdicts.iter().all(|&count| count > 0), "{verdicts:?}");
    }
}
