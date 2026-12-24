//! The nodes one search has reached: a dense index from node to visit, and the
//! visits themselves in the order the search reached them.

use crate::chipdb::{NodeId, NodeMap, PipId};

use super::astar::PathCost;

/// The best arrival at one node: its cost and penalty, the pip it came through
/// with that pip's source, and whether the node was expanded.
#[derive(Clone, Copy)]
pub struct Visit<S> {
    pub node: NodeId,
    pub cost: PathCost,
    pub penalty: PathCost,
    pub parent: Option<(PipId, NodeId)>,
    pub expanded: bool,
    /// What the search itself keeps for the node.
    pub state: S,
}

impl<S> Visit<S> {
    #[inline]
    pub fn score(&self) -> PathCost {
        self.cost + self.penalty
    }
}

pub struct Visits<S> {
    index: NodeMap<u32>,
    visits: Vec<Visit<S>>,
}

impl<S> Default for Visits<S> {
    fn default() -> Self {
        Self {
            index: NodeMap::default(),
            visits: Vec::new(),
        }
    }
}

impl<S: Default> Visits<S> {
    /// Forget every visit and make room for nodes `0..nodes`.
    pub fn begin(&mut self, nodes: usize) {
        self.visits.clear();
        self.index.reset(nodes);
    }

    #[inline]
    pub fn get(&self, node: NodeId) -> Option<&Visit<S>> {
        self.index
            .get(node)
            .map(|&index| &self.visits[index as usize])
    }

    #[inline]
    pub fn get_mut(&mut self, node: NodeId) -> Option<&mut Visit<S>> {
        self.index
            .get(node)
            .map(|&index| &mut self.visits[index as usize])
    }

    /// Record an arrival at `node` if it scores below the best so far, which
    /// keeps the node's expanded flag and state; false if it does not.
    #[inline]
    pub fn improve(
        &mut self,
        node: NodeId,
        cost: PathCost,
        penalty: PathCost,
        parent: Option<(PipId, NodeId)>,
    ) -> bool {
        if let Some(visit) = self.get_mut(node) {
            let improves = cost + penalty < visit.score();
            if improves {
                visit.cost = cost;
                visit.penalty = penalty;
                visit.parent = parent;
            }
            return improves;
        }
        let index =
            u32::try_from(self.visits.len()).expect("a search visits fewer than 2^32 nodes");
        self.index.insert(node, index);
        self.visits.push(Visit {
            node,
            cost,
            penalty,
            parent,
            expanded: false,
            state: S::default(),
        });
        true
    }

    /// The pips from `end` back to where the search started, following each visit's parent.
    /// Panics if the search never reached `end`.
    pub fn pips_back_from(&self, end: NodeId) -> impl Iterator<Item = PipId> + '_ {
        let parent = |node| {
            self.get(node)
                .expect("every node on a reached path has a visit")
                .parent
        };
        std::iter::successors(parent(end), move |&(_, from)| parent(from)).map(|(pip, _)| pip)
    }

    /// The pips from a source to `end`, as [`Self::pips_back_from`] reversed.
    pub fn path_to(&self, end: NodeId) -> Vec<PipId> {
        let mut pips: Vec<PipId> = self.pips_back_from(end).collect();
        pips.reverse();
        pips
    }

    /// Every visit, in the order the search first reached its node.
    pub fn iter(&self) -> std::slice::Iter<'_, Visit<S>> {
        self.visits.iter()
    }
}
