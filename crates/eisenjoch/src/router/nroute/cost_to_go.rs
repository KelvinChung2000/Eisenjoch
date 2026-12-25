//! Per-sink cost-to-go lower bound for nRoute, from a reverse Dijkstra over congestion-free
//! edge costs that resumes across searches and passes (Silver's Reverse Resumable A*). Settled
//! distances, tentative boundary and radius persist between searches; a [`ReverseSearch`] loads
//! and folds them back. Under the [`ForwardField`] of a net, a search pops by d + min(F, cap),
//! which settles towards the tree of the net and keeps every settled d exact.

use rustc_hash::FxHashSet;

use super::costs::DelayWeight;
use super::forward_field::{ForwardField, TreeStamp};
use super::frontier::{Frontier, Potential};
use super::lent::Lent;
use super::node_distances::NodeDistances;
use crate::chipdb::{NodeId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;

/// Heuristic value of a node from which the sink cannot be reached inside the box.
pub const UNREACHABLE: DelayT = DelayT::MAX / 4;

/// The least an nRoute edge can add on arrival at a node, whatever the congestion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FloorPenalty(DelayT);

impl FloorPenalty {
    pub fn new(penalty: DelayT) -> Self {
        assert!(penalty >= 0, "floor penalty {penalty} is non-negative");
        Self(penalty)
    }

    pub fn get(self) -> DelayT {
        self.0
    }
}

#[cfg(feature = "router-profile")]
#[derive(Clone, Copy, Debug)]
pub struct Footprint {
    pub settled: usize,
    pub boundary: usize,
    pub retained_bytes: usize,
    pub tiles: usize,
    pub max_distance: DelayT,
}

/// The least distance or key among the tentative labels, or `Exhausted`
/// once none is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Radius {
    Open(DelayT),
    Exhausted,
}

/// What the reverse search knows of one node's cost-to-go.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Settled(DelayT),
    BeyondRadius,
    Unreachable,
}

/// The least key of a closed boundary under the potential of one tree.
#[derive(Clone, Copy)]
struct TreeBound {
    tree: TreeStamp,
    cap: DelayT,
    least_key: DelayT,
}

/// Exact congestion-free distance to `sink` of every node settled so far,
/// over pips whose tile lies in `bbox`, with every pip delay scaled by `weight`.
pub struct CostToGo {
    sink: WireId,
    pub(super) bbox: BoundingBox,
    pub(super) weight: DelayWeight,
    floor_penalty: FloorPenalty,
    pub(super) settled: NodeDistances,
    boundary: NodeDistances,
    radius: Radius,
    tree_bound: Option<TreeBound>,
}

impl CostToGo {
    pub fn new(
        ctx: &Context,
        sink: WireId,
        bbox: BoundingBox,
        floor_penalty: FloorPenalty,
    ) -> Self {
        Self {
            sink,
            bbox,
            weight: DelayWeight::UNIT,
            floor_penalty,
            settled: NodeDistances::default(),
            boundary: NodeDistances::default()
                .merged(&mut [(ctx.chipdb().routing_graph().node(sink), 0)]),
            radius: Radius::Open(0),
            tree_bound: None,
        }
    }

    /// Forget every distance and restart under `weight` rounded down, unless
    /// the distances already bound searches of that weight closely.
    pub fn fit_weight(&mut self, ctx: &Context, weight: DelayWeight) {
        if !self.weight.bounds(weight) {
            *self = Self {
                weight: weight.rounded_down(),
                ..Self::new(ctx, self.sink, self.bbox, self.floor_penalty)
            };
        }
    }

    /// The `sources` this cost-to-go has settled, with their distances. `field`
    /// must hold exactly `sources`.
    pub fn settled_sources(
        &self,
        ctx: &Context,
        sources: &FxHashSet<WireId>,
        field: &ForwardField,
    ) -> Vec<(NodeId, DelayT)> {
        if self.settled.len() < sources.len() {
            let settled = self.settled.iter();
            return settled.filter(|&(node, _)| field.is_seed(node)).collect();
        }
        let graph = ctx.chipdb().routing_graph();
        let nodes = sources.iter().map(|&source| graph.node(source));
        nodes
            .filter_map(|node| Some((node, self.settled.get(node)?)))
            .collect()
    }

    pub fn weight(&self) -> DelayWeight {
        self.weight
    }

    pub fn sink(&self) -> WireId {
        self.sink
    }

    pub fn bbox(&self) -> &BoundingBox {
        &self.bbox
    }

    /// Nodes this cost-to-go has an exact distance for.
    pub fn settled_nodes(&self) -> usize {
        self.settled.len()
    }

    /// Open the reverse search for one forward search, directed by `field`
    /// when given. The boundary is not loaded until the first
    /// [`ReverseSearch::settle_next`]. Panics if `field` covers another box.
    pub fn reverse_search<'a>(
        &'a mut self,
        ctx: &'a Context,
        field: Option<&'a mut ForwardField>,
    ) -> ReverseSearch<'a> {
        if let Some(field) = &field {
            assert_eq!(
                field.bbox(),
                &self.bbox,
                "a forward field directs only a reverse search in its own box"
            );
        }
        let known = field.as_deref().and_then(|field| {
            self.tree_bound
                .filter(|bound| bound.tree == field.tree() && self.radius != Radius::Exhausted)
        });
        let (least_key, cap) = known.map_or((self.radius, 0), |bound| {
            (Radius::Open(bound.least_key), bound.cap)
        });
        ReverseSearch {
            ctx,
            cost_to_go: self,
            frontier: None,
            potential: Potential { field, cap },
            least_key,
        }
    }

    fn load_frontier(&self, ctx: &Context, potential: &Potential) -> Lent<Frontier> {
        assert_eq!(
            self.boundary.radius(),
            self.radius,
            "the radius is the least boundary distance"
        );
        Frontier::load(
            &self.boundary,
            ctx.chipdb().routing_graph().nodes(),
            potential,
        )
    }

    #[cfg(feature = "router-profile")]
    pub fn footprint(&self, ctx: &Context) -> Footprint {
        let graph = ctx.chipdb().routing_graph();
        Footprint {
            settled: self.settled.len(),
            boundary: self.boundary.len(),
            retained_bytes: self.settled.retained_bytes() + self.boundary.retained_bytes(),
            tiles: self
                .settled
                .iter()
                .collect::<Vec<_>>()
                .chunk_by(|&(a, _), &(b, _)| graph.wire(a).tile() == graph.wire(b).tile())
                .count(),
            max_distance: self
                .settled
                .iter()
                .map(|(_, distance)| distance)
                .max()
                .unwrap_or(0),
        }
    }

    #[cfg(feature = "router-profile")]
    pub fn settled_keys<'a>(&'a self, ctx: &'a Context) -> impl Iterator<Item = WireId> + 'a {
        let graph = ctx.chipdb().routing_graph();
        self.settled.iter().map(|(node, _)| graph.wire(node))
    }

    /// Lower bound on the nRoute cost from `node` to the sink: the settled
    /// distance, else [`Self::unsettled_bound`].
    pub fn lower_bound(&self, ctx: &Context, node: WireId) -> DelayT {
        self.settled
            .get(ctx.chipdb().routing_graph().node(node))
            .unwrap_or_else(|| self.unsettled_bound())
    }

    /// Lower bound on the distance of every unsettled node: the least boundary
    /// distance, else [`UNREACHABLE`]. Settled distances may exceed it.
    pub fn unsettled_bound(&self) -> DelayT {
        match self.radius {
            Radius::Open(radius) => radius,
            Radius::Exhausted => UNREACHABLE,
        }
    }
}

/// The reverse search of one [`CostToGo`], live for one forward search.
pub struct ReverseSearch<'a> {
    ctx: &'a Context,
    cost_to_go: &'a mut CostToGo,
    frontier: Option<Lent<Frontier>>,
    potential: Potential<'a>,
    least_key: Radius,
}

impl ReverseSearch<'_> {
    pub fn bbox(&self) -> &BoundingBox {
        &self.cost_to_go.bbox
    }

    /// Raise the cap, and with it the least key, as far as the stored boundary
    /// allows without loading it. False once the frontier is loaded or when the
    /// least key stays, so only a settle can raise it.
    pub fn tighten(&mut self) -> bool {
        let Radius::Open(stored) = self.least_key else {
            return false;
        };
        let Some(field) = self.potential.field.as_deref_mut() else {
            return false;
        };
        let boundary = &self.cost_to_go.boundary;
        let Radius::Open(radius) = self.cost_to_go.radius else {
            return false;
        };
        if self.frontier.is_some() {
            return false;
        }
        let cap = field.advance(self.ctx, boundary.len(), stored, |_, _| {});
        if cap <= self.potential.cap {
            return false;
        }
        self.potential.cap = cap;
        let least = boundary.least_key(radius + cap, |node| {
            field.label(node).map_or(cap, |distance| distance.min(cap))
        });
        self.least_key = Radius::Open(least);
        least > stored
    }

    /// Whether the directing field holds `node` as a source.
    #[inline]
    pub fn holds_source(&self, node: NodeId) -> bool {
        let field = self.potential.field.as_deref();
        field.is_some_and(|field| field.is_seed(node))
    }

    /// The least key d + pi among the tentative labels. An unsettled node u
    /// has d(u) >= least key - pi(u).
    pub fn least_key(&self) -> Radius {
        self.least_key
    }

    /// The cap on pi, so pi(u) <= min(cap, F(u)) for every node u.
    pub fn potential_cap(&self) -> DelayT {
        self.potential.cap
    }

    /// Capped nodes this search moved to the near queue as the cap passed F.
    pub fn promoted(&self) -> u32 {
        self.frontier
            .as_ref()
            .map_or(0, |frontier| frontier.promoted())
    }

    /// Nodes the directing field has settled since it was made.
    pub fn field_settles(&self) -> usize {
        self.potential
            .field
            .as_deref()
            .map_or(0, ForwardField::settles)
    }

    pub fn reach(&self, node: NodeId) -> Reach {
        let folded = &self.cost_to_go.settled;
        let settled = match &self.frontier {
            Some(frontier) => frontier.settled(node, folded),
            None => folded.get(node),
        };
        match (settled, self.least_key) {
            (Some(distance), _) => Reach::Settled(distance),
            (None, Radius::Open(_)) => Reach::BeyondRadius,
            (None, Radius::Exhausted) => Reach::Unreachable,
        }
    }

    /// Settle the tentative node of least key and return it with its
    /// distance, or `None` once the box is exhausted.
    pub fn settle_next(&mut self) -> Option<(NodeId, DelayT)> {
        let Radius::Open(least_key) = self.least_key else {
            return None;
        };
        let ctx = self.ctx;
        let cost_to_go = &*self.cost_to_go;
        let potential = &mut self.potential;
        let frontier = self.frontier.get_or_insert_with(|| {
            if let Some(field) = potential.field.as_deref_mut() {
                field.settle_below(ctx, potential.cap);
            }
            cost_to_go.load_frontier(ctx, potential)
        });
        let head = frontier
            .settle_next(potential.cap)
            .expect("an open least key belongs to a live frontier entry");
        assert_eq!(head.key(), least_key, "the settle pops the least key");
        assert_eq!(
            head.key(),
            head.distance + potential.of(head.node()),
            "{:?} settles under its key d + pi",
            head.node()
        );
        frontier.relax_uphill(
            ctx,
            cost_to_go,
            head.distance + cost_to_go.floor_penalty.0,
            head.node(),
            potential,
        );
        let mut next = frontier.head(potential.cap);
        if let Some(least) = next {
            if frontier.raise(ctx, potential, least.key()) {
                next = frontier.head(potential.cap);
            }
        }
        self.least_key = next.map_or(Radius::Exhausted, |least| {
            assert!(
                least.key() >= least_key,
                "the least key {} never falls below a settled key {least_key}",
                least.key()
            );
            Radius::Open(least.key())
        });
        Some((head.node(), head.distance))
    }

    /// Fold what this search settled into the compact store and keep its
    /// tentative labels as the boundary.
    pub fn close(self) {
        self.cost_to_go.tree_bound = match (&self.potential.field, self.least_key) {
            (Some(field), Radius::Open(least_key)) => Some(TreeBound {
                tree: field.tree(),
                cap: self.potential.cap,
                least_key,
            }),
            (None, _) | (_, Radius::Exhausted) => None,
        };
        if let Some(mut frontier) = self.frontier {
            let (settled, boundary) = frontier.fold(&self.cost_to_go.settled);
            self.cost_to_go.radius = boundary.radius();
            self.cost_to_go.settled = settled;
            self.cost_to_go.boundary = boundary;
        }
    }
}
