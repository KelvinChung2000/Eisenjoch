//! The cheapest path between two ends of the routing graph, searched from both at once.

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::chipdb::{NodeId, PipId, RoutingGraph};
use crate::router::search::astar::PathCost;
use crate::router::search::visits::Visits;

/// What a path pays. Every cost is at least 0.
pub(super) trait PathCosts {
    /// Whether no path can enter or leave `node`.
    fn is_blocked(&self, node: NodeId) -> bool;

    /// The cost of `pip`, which drives `driven`. `None` keeps paths off it.
    fn pip_cost(&self, pip: PipId, driven: NodeId) -> Option<PathCost>;
}

/// A pip as one side of the search takes it, to the node that it reaches.
struct Step {
    pip: PipId,
    reached: NodeId,
    driven: NodeId,
}

/// Where the two sides meet at the least cost so far.
#[derive(Clone, Copy)]
struct Meeting {
    cost: PathCost,
    node: NodeId,
}

/// The uniform-cost search from one end.
struct Side<'a> {
    visits: &'a mut Visits<()>,
    queue: BinaryHeap<Reverse<(PathCost, NodeId)>>,
}

thread_local! {
    static VISITS: RefCell<[Visits<()>; 2]> = RefCell::default();
}

impl<'a> Side<'a> {
    fn new(visits: &'a mut Visits<()>, graph: &RoutingGraph) -> Self {
        visits.begin(graph.nodes());
        let queue = BinaryHeap::new();
        Self { visits, queue }
    }

    fn cost(&self, node: NodeId) -> Option<PathCost> {
        self.visits.get(node).map(|visit| visit.cost)
    }

    fn reach(&mut self, node: NodeId, cost: PathCost, parent: Option<(PipId, NodeId)>) -> bool {
        let improves = self.visits.improve(node, cost, 0, parent);
        if improves {
            self.queue.push(Reverse((cost, node)));
        }
        improves
    }

    fn lowest_cost(&self) -> Option<PathCost> {
        self.queue.peek().map(|&Reverse((cost, _))| cost)
    }

    /// Takes the cheapest node and each step from it. Returns the cheapest new meeting with
    /// `other`, if one costs less than `best`.
    fn advance<S: Iterator<Item = Step>>(
        &mut self,
        other: &Self,
        mut best: Option<Meeting>,
        costs: &impl PathCosts,
        steps: impl FnOnce(NodeId) -> S,
    ) -> Option<Meeting> {
        let Some(Reverse((from_cost, from))) = self.queue.pop() else {
            return best;
        };
        if self.cost(from).is_some_and(|cost| cost < from_cost) {
            return best;
        }
        for Step {
            pip,
            reached,
            driven,
        } in steps(from)
        {
            let is_settled = self.cost(reached).is_some_and(|cost| cost <= from_cost);
            if is_settled || costs.is_blocked(reached) {
                continue;
            }
            let Some(pip_cost) = costs.pip_cost(pip, driven) else {
                continue;
            };
            let cost = from_cost + pip_cost;
            if !self.reach(reached, cost, Some((pip, from))) {
                continue;
            }
            if let Some(rest) = other.cost(reached) {
                let node = reached;
                let cost = cost + rest;
                if best.is_none_or(|best| cost < best.cost) {
                    best = Some(Meeting { cost, node });
                }
            }
        }
        best
    }
}

/// The cost and the pips of the cheapest path from one of `starts` to `end`, which is not a
/// start. A start comes with what it costs to leave from there.
pub(super) fn cheapest_path(
    graph: &RoutingGraph,
    starts: impl Iterator<Item = (NodeId, PathCost)>,
    end: NodeId,
    costs: &impl PathCosts,
) -> Option<(PathCost, Vec<PipId>)> {
    VISITS.with_borrow_mut(|[down, up]| {
        let (mut down, mut up) = (Side::new(down, graph), Side::new(up, graph));
        for (start, cost) in starts {
            down.reach(start, cost, None);
        }
        up.reach(end, 0, None);
        let mut best: Option<Meeting> = None;
        while let (Some(above), Some(below)) = (down.lowest_cost(), up.lowest_cost()) {
            if best.is_some_and(|best| above + below >= best.cost) {
                break;
            }
            best = match down.queue.len() <= up.queue.len() {
                true => down.advance(&up, best, costs, |from| {
                    let arcs = graph.downhill(from).flat_map(|arcs| arcs.iter());
                    arcs.map(|arc| Step {
                        pip: arc.pip,
                        reached: arc.node,
                        driven: arc.node,
                    })
                }),
                false => up.advance(&down, best, costs, |from| {
                    let arcs = graph.uphill(from).flat_map(|arcs| arcs.iter());
                    arcs.map(move |arc| Step {
                        pip: arc.pip,
                        reached: arc.node,
                        driven: from,
                    })
                }),
            };
        }
        let Meeting { cost, node } = best?;
        let mut pips = down.visits.path_to(node);
        pips.extend(up.visits.path_to(node).into_iter().rev());
        Some((cost, pips))
    })
}

#[cfg(test)]
mod tests {
    use petgraph::algo::dijkstra;
    use petgraph::graph::DiGraph;
    use rstest::rstest;
    use rustc_hash::{FxHashMap, FxHashSet};

    use super::*;
    use crate::chipdb::fabric::{Fabric, FabricPip, FabricTileType};
    use crate::chipdb::{ChipDb, FormatVersion, WireId};
    use crate::context::DeterministicRng;

    struct Priced {
        blocked: FxHashSet<NodeId>,
        pips: FxHashMap<PipId, PathCost>,
    }

    impl PathCosts for Priced {
        fn is_blocked(&self, node: NodeId) -> bool {
            self.blocked.contains(&node)
        }

        fn pip_cost(&self, pip: PipId, _driven: NodeId) -> Option<PathCost> {
            self.pips.get(&pip).copied()
        }
    }

    fn one_tile(rng: &mut DeterministicRng, wires: i32, pips: i32) -> ChipDb {
        let mut wire = || rng.rng_n(wires) as usize;
        let pips = (0..pips).map(|_| FabricPip {
            source: wire(),
            destination: wire(),
        });
        let tile_type = FabricTileType {
            name: "T".to_owned(),
            pips: pips.collect(),
            wires: (0..wires).map(|wire| format!("w{wire}")).collect(),
            bels: vec![],
        };
        let fabric = Fabric {
            tile_types: vec![tile_type],
            grid: vec![vec![0]],
            ..Fabric::default()
        };
        ChipDb::from_bytes(&fabric.to_bytes(FormatVersion::V6)).expect("the fabric loads")
    }

    /// The end is wire 0. The reference graph has one more node, with an edge to each start.
    #[rstest]
    #[case::sparse(12, 24)]
    #[case::dense(12, 60)]
    #[case::long(60, 150)]
    fn path_costs_what_dijkstra_finds(#[case] wires: i32, #[case] pips: i32) {
        const PIP_COSTS: [Option<PathCost>; 6] =
            [None, Some(0), Some(0), Some(1), Some(2), Some(9)];
        let mut found = 0;
        for seed in 1..=300 {
            let mut rng = DeterministicRng::new(seed);
            let chipdb = one_tile(&mut rng, wires, pips);
            let graph = chipdb.routing_graph();
            let node = |wire: i32| graph.node(WireId::new(0, wire));
            let mut starts: FxHashMap<i32, PathCost> = FxHashMap::default();
            for _ in 0..=rng.rng_n(3) {
                starts.insert(1 + rng.rng_n(wires - 1), rng.rng_n(8).into());
            }
            let is_blocked: Vec<bool> = (0..wires)
                .map(|wire| wire != 0 && !starts.contains_key(&wire) && rng.rng_n(10) == 0)
                .collect();
            let priced = (0..pips).map(|pip| PipId::new(0, pip));
            let costs = Priced {
                blocked: (0..wires)
                    .filter(|&wire| is_blocked[wire as usize])
                    .map(node)
                    .collect(),
                pips: priced
                    .filter_map(|pip| Some((pip, PIP_COSTS[rng.rng_n(6) as usize]?)))
                    .collect(),
            };

            let ends = |pip| {
                (
                    chipdb.pip_src_wire(pip).index(),
                    chipdb.pip_dst_wire(pip).index(),
                )
            };
            let edges = costs.pips.iter().map(|(&pip, &cost)| (ends(pip), cost));
            let edges = edges
                .filter(|((from, to), _)| !is_blocked[*from as usize] && !is_blocked[*to as usize])
                .chain(starts.iter().map(|(&start, &cost)| ((wires, start), cost)))
                .map(|((from, to), cost)| (from as u32, to as u32, cost));
            let reference = DiGraph::<(), PathCost>::from_edges(edges);
            let (source, end) = ((wires as u32).into(), 0.into());
            let expected = dijkstra(&reference, source, Some(end), |edge| *edge.weight());

            let from = starts.iter().map(|(&start, &cost)| (node(start), cost));
            let path = cheapest_path(graph, from, node(0), &costs);
            let cost = path.as_ref().map(|&(cost, _)| cost);
            assert_eq!(cost, expected.get(&end).copied(), "seed {seed}");
            let Some((cost, path)) = path else {
                continue;
            };
            found += 1;
            let of_pips: PathCost = path.iter().map(|pip| costs.pips[pip]).sum();
            assert_eq!(starts[&ends(path[0]).0] + of_pips, cost);
            assert_eq!(ends(path[path.len() - 1]).1, 0);
            assert!(path
                .windows(2)
                .all(|pips| ends(pips[0]).1 == ends(pips[1]).0));
        }
        assert!((10..=290).contains(&found), "found {found}");
    }
}
