use super::{NodeId, PipArc, RoutingGraph};
use crate::chipdb::PipId;

/// Which way an expansion follows the pips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// From a node to those it drives.
    Downhill,
    /// From a node to those that drive it.
    Uphill,
}

/// The arcs that an expansion follows. The tile is that of the arc's pip.
pub trait ArcFilter {
    #[inline]
    fn admits_tile(&self, _tile: (i32, i32)) -> bool {
        true
    }

    #[inline]
    fn admits_pip(&self, _pip: PipId) -> bool {
        true
    }
}

/// Every arc of the device, whether or not a net may use its pip.
#[derive(Clone, Copy, Debug)]
pub struct EveryArc;

impl ArcFilter for EveryArc {}

impl RoutingGraph {
    /// The arcs between `node` and its neighbours in `direction` that `filter` admits.
    #[inline]
    pub fn expand<'a>(
        &'a self,
        direction: Direction,
        node: NodeId,
        filter: &'a impl ArcFilter,
    ) -> impl Iterator<Item = PipArc> + 'a {
        let arcs = match direction {
            Direction::Downhill => &self.downhill,
            Direction::Uphill => &self.uphill,
        };
        arcs.of(node, self.width, &self.pips)
            .filter(|arcs| filter.admits_tile(arcs.tile_xy()))
            .flat_map(|arcs| arcs.iter().filter(|arc| filter.admits_pip(arc.pip)))
    }
}
