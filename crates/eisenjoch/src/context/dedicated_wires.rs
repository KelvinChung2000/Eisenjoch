//! Wires that the general routing does not reach, such as those of a carry chain between tiles.

use rustc_hash::FxHashSet;

use super::Context;
use crate::chipdb::{Direction, EveryArc, WireId};

/// The general routing leads to more wires than any dedicated connection has.
pub(crate) const MOST_DEDICATED_WIRES: usize = 256;

/// Whether the wires that lead to `wire`, or that it leads to, are more than those of a dedicated
/// connection.
pub(crate) fn meets_general_routing(ctx: &Context, wire: WireId, direction: Direction) -> bool {
    let graph = ctx.chipdb().routing_graph();
    let start = graph.node(wire);
    let mut seen = FxHashSet::from_iter([start]);
    let mut open = vec![start];
    while let Some(node) = open.pop() {
        let next = graph.expand(direction, node, &EveryArc).map(|arc| arc.node);
        open.extend(next.filter(|&node| seen.insert(node)));
        if seen.len() > MOST_DEDICATED_WIRES {
            return true;
        }
    }
    false
}
