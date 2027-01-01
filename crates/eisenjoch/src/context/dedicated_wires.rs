//! Wires that the general routing does not reach, such as those of a carry chain between tiles.

use rustc_hash::FxHashSet;

use super::Context;
use crate::chipdb::WireId;

/// The general routing leads to more wires than any dedicated connection has.
pub(crate) const MOST_DEDICATED_WIRES: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Direction {
    Uphill,
    Downhill,
}

/// Whether the wires that lead to `wire`, or that it leads to, are more than those of a dedicated
/// connection.
pub(crate) fn meets_general_routing(ctx: &Context, wire: WireId, direction: Direction) -> bool {
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let start = chipdb.canonical_wire(wire);
    let mut seen = FxHashSet::from_iter([start]);
    let mut open = vec![start];
    while let Some(wire) = open.pop() {
        let mut visit = |next: WireId| {
            if seen.insert(next) {
                open.push(next);
            }
        };
        match direction {
            Direction::Uphill => {
                graph
                    .uphill_of(wire)
                    .for_each(|arc| visit(graph.wire(arc.node)));
            }
            Direction::Downhill => {
                graph
                    .downhill_of(wire)
                    .for_each(|arc| visit(graph.wire(arc.node)));
            }
        }
        if seen.len() > MOST_DEDICATED_WIRES {
            return true;
        }
    }
    false
}
