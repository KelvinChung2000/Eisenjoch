//! The search from the sink that meets a forward A*, as when a road next to the
//! destination is closed. It runs under live edge costs and settles nodes by
//! excess: their live cost to the sink over their congestion-free one. The least
//! open excess raises the forward estimate of every node it has yet to settle.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::chipdb::{NodeId, PipArc, PipId};
use crate::context::Context;

use super::cost_to_go::{Reach, ReverseSearch};
use crate::router::search::astar::{PathCost, PathCostModel};
use crate::router::search::visits::{Visit, Visits};

#[derive(Clone, Copy)]
struct Meeting {
    cost: PathCost,
    node: NodeId,
}

pub(super) struct SinkSide<'a> {
    /// Tentative nodes by a lower bound on their excess, with their live cost.
    open: BinaryHeap<Reverse<(PathCost, PathCost, NodeId)>>,
    visits: &'a mut Visits<()>,
    /// The cheapest path found through a node both searches reached.
    best: Option<Meeting>,
}

impl<'a> SinkSide<'a> {
    pub(super) fn new(sink: NodeId, visits: &'a mut Visits<()>) -> Self {
        visits.improve(sink, 0, 0, None);
        Self {
            open: BinaryHeap::from([Reverse((0, 0, sink))]),
            visits,
            best: None,
        }
    }

    /// No path whose forward estimate reaches this limit beats the best one.
    pub(super) fn estimate_limit(&self) -> PathCost {
        let Some(&Reverse((excess, ..))) = self.open.peek() else {
            return PathCost::MIN;
        };
        self.best
            .map_or(PathCost::MAX, |best| best.cost.saturating_sub(excess))
    }

    pub(super) fn has_settled(&self, node: NodeId) -> bool {
        self.visits.get(node).is_some_and(|visit| visit.expanded)
    }

    pub(super) fn meeting(&self) -> Option<NodeId> {
        self.best.map(|best| best.node)
    }

    /// Note the path through `node`, which the forward search reaches for `cost`.
    pub(super) fn meet(&mut self, node: NodeId, cost: PathCost) {
        let Some(behind) = self.visits.get(node) else {
            return;
        };
        let cost = cost + behind.score();
        if self.best.is_none_or(|best| cost < best.cost) {
            self.best = Some(Meeting { cost, node });
        }
    }

    /// Settle the open node of least excess, unless the congestion-free distance
    /// of that node is still unknown.
    pub(super) fn settle<M: PathCostModel, S: Default>(
        &mut self,
        ctx: &Context,
        model: &M,
        reverse: &ReverseSearch,
        forward: &Visits<S>,
    ) {
        while let Some(&Reverse((bound, cost, node))) = self.open.peek() {
            let visit = self.visits.get_mut(node).expect("an open node has a visit");
            if visit.expanded || visit.score() < cost {
                self.open.pop();
                continue;
            }
            let Reach::Settled(distance) = reverse.reach(node) else {
                return;
            };
            self.open.pop();
            let excess = cost - PathCost::from(distance);
            assert!(
                excess >= bound,
                "{node:?} has excess {excess} below {bound}"
            );
            if excess > bound {
                self.open.push(Reverse((excess, cost, node)));
                continue;
            }
            visit.expanded = true;
            let settled = *visit;
            self.expand(ctx, model, reverse, forward, settled, excess);
            return;
        }
    }

    fn expand<M: PathCostModel, S: Default>(
        &mut self,
        ctx: &Context,
        model: &M,
        reverse: &ReverseSearch,
        forward: &Visits<S>,
        to: Visit<()>,
        excess: PathCost,
    ) {
        let graph = ctx.chipdb().routing_graph();
        let wire = graph.wire(to.node);
        if reverse.holds_source(to.node) || model.is_blocked(ctx, wire) {
            return;
        }
        let penalty = to.penalty + PathCost::from(model.wire_penalty(ctx, wire));
        for arcs in graph.uphill(to.node) {
            let (x, y) = arcs.tile_xy();
            if !model.bboxes()[0].contains(x, y) {
                continue;
            }
            for arc in arcs.iter() {
                let PipArc { pip, node, .. } = arc;
                if !ctx.check_pip_avail(pip) {
                    continue;
                }
                let cost = to.cost + PathCost::from(model.pip_cost(ctx, &arc));
                if !self
                    .visits
                    .improve(node, cost, penalty, Some((pip, to.node)))
                {
                    continue;
                }
                self.open.push(Reverse((excess, cost + penalty, node)));
                if let Some(ahead) = forward.get(node) {
                    self.meet(node, ahead.score());
                }
            }
        }
    }

    pub(super) fn arrival(&self, node: NodeId) -> &Visit<()> {
        self.visits
            .get(node)
            .expect("the sink side reached the node")
    }

    /// The pips from `node` to the sink.
    pub(super) fn path_from(&self, node: NodeId) -> impl Iterator<Item = PipId> + '_ {
        let next = |node| self.arrival(node).parent;
        std::iter::successors(next(node), move |&(_, node)| next(node)).map(|(pip, _)| pip)
    }
}
