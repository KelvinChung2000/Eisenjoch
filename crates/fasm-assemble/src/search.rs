use crate::Occupancy;
use fasm_device::{Device, NodeId, PipId};
use fasm_elaborate::WireDriver;
use rustc_hash::FxHashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;
use thiserror::Error;

/// Why no route joins a net to a sink.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Unroutable {
    #[error("the net already reaches the sink")]
    AlreadyReached,
    #[error("{driver} already drives the sink")]
    AlreadyDriven { driver: WireDriver },
    #[error("the sink is prohibited. Choose another sink, or change the `prohibit`")]
    Prohibited,
    #[error(
        "no route has {max_pips} PIPs or fewer. PIPs that need features in other tiles are not \
         searched"
    )]
    TooLong { max_pips: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Downhill,
    Uphill,
}

impl Direction {
    fn back(self) -> Self {
        match self {
            Self::Downhill => Self::Uphill,
            Self::Uphill => Self::Downhill,
        }
    }
}

/// The parts of a device that a search may use.
pub(crate) trait Space: Clone {
    fn device(&self) -> &Device;

    fn is_free(&self, pip: PipId) -> bool;

    /// Whether `pip` leaves a tie-off that can start the route.
    fn is_tied(&self, pip: PipId) -> bool;
}

impl Space for &Occupancy<'_> {
    fn device(&self) -> &Device {
        self.device
    }

    fn is_free(&self, pip: PipId) -> bool {
        !self.device.needs_other_tiles(pip) && Occupancy::is_free(self, pip)
    }

    fn is_tied(&self, _: PipId) -> bool {
        false
    }
}

/// A breadth-first search from one end of a route.
struct Wave {
    direction: Direction,
    depth: usize,
    front: Vec<NodeId>,
    /// The distance of each node that the wave has reached.
    distances: FxHashMap<NodeId, usize>,
}

impl Wave {
    fn new(start: &[NodeId], direction: Direction) -> Self {
        let mut distances = FxHashMap::default();
        Self {
            direction,
            depth: 0,
            front: (start.iter().copied())
                .filter(|&node| distances.insert(node, 0).is_none())
                .collect(),
            distances,
        }
    }

    /// Goes one PIP further. Returns each node with a PIP from a tie-off.
    fn advance(&mut self, space: &impl Space) -> Vec<Meeting> {
        self.depth += 1;
        let device = space.device();
        let mut tied = Vec::new();
        for up in std::mem::take(&mut self.front) {
            for pip in pips(device, self.direction, up) {
                if !space.is_free(pip) {
                    continue;
                }
                if self.direction == Direction::Uphill && space.is_tied(pip) {
                    tied.push(Meeting::TieOff { pip, up });
                }
                let next = far_node(device, self.direction, pip);
                if let Entry::Vacant(entry) = self.distances.entry(next) {
                    entry.insert(self.depth);
                    self.front.push(next);
                }
            }
        }
        tied
    }
}

/// The node at the end of `pip` that a search in `direction` reaches.
fn far_node(device: &Device, direction: Direction, pip: PipId) -> NodeId {
    match direction {
        Direction::Downhill => device.destination_node(pip),
        Direction::Uphill => device.source_node(pip),
    }
}

fn pips(device: &Device, direction: Direction, node: NodeId) -> Vec<PipId> {
    match direction {
        Direction::Downhill => device.downhill(node),
        Direction::Uphill => device.uphill(node),
    }
}

/// Where the two halves of a route join.
#[derive(Clone, Copy)]
enum Meeting {
    Node(NodeId),
    TieOff { pip: PipId, up: NodeId },
}

/// The search for every path with the fewest PIPs from one of several nodes to another.
pub(crate) struct Search<S> {
    space: S,
    down: Arc<Wave>,
    up: Arc<Wave>,
    meetings: Vec<Meeting>,
}

impl<S: Space> Search<S> {
    /// Searches from the nodes of `start` or, with `from_tie_off`, from a tie-off too.
    /// Returns `None` if no path has `max_pips` or fewer.
    pub(crate) fn new(
        space: S,
        start: &[NodeId],
        from_tie_off: bool,
        sink: NodeId,
        max_pips: usize,
    ) -> Option<Self> {
        let mut down = Wave::new(start, Direction::Downhill);
        let mut up = Wave::new(&[sink], Direction::Uphill);
        let mut meetings = Vec::new();
        while meetings.is_empty() {
            let is_stuck = up.front.is_empty() || (down.front.is_empty() && !from_tie_off);
            if down.depth + up.depth == max_pips || is_stuck {
                return None;
            }
            let goes_down = !from_tie_off && down.front.len() <= up.front.len();
            meetings = if goes_down { &mut down } else { &mut up }.advance(&space);
            let (near, far) = if goes_down {
                (&down, &up)
            } else {
                (&up, &down)
            };
            let met = near.front.iter().copied();
            meetings.extend(
                met.filter(|node| far.distances.contains_key(node))
                    .map(Meeting::Node),
            );
        }
        Some(Self {
            space,
            down: Arc::new(down),
            up: Arc::new(up),
            meetings,
        })
    }

    /// Every path with the fewest PIPs, each in order from the start to the sink.
    pub(crate) fn paths(&self) -> impl Iterator<Item = Vec<PipId>> + use<S> {
        let (space, down, up) = (self.space.clone(), self.down.clone(), self.up.clone());
        self.meetings.clone().into_iter().flat_map(move |meeting| {
            let (heads, tail) = match meeting {
                Meeting::Node(node) => {
                    let head = Retrace::new(space.clone(), down.clone(), node);
                    (Some(head), node)
                }
                Meeting::TieOff { up, .. } => (None, up),
            };
            let tied = match meeting {
                Meeting::Node(_) => None,
                Meeting::TieOff { pip, .. } => Some(vec![pip]),
            };
            let (space, up) = (space.clone(), up.clone());
            (heads.into_iter().flatten())
                .chain(tied)
                .flat_map(move |head| {
                    Retrace::new(space.clone(), up.clone(), tail)
                        .map(move |tail| head.iter().rev().chain(&tail).copied().collect())
                })
        })
    }
}

/// The search for every route with the fewest PIPs from a net to a sink. A route may
/// start anywhere that the net already reaches. PIPs that need features in other tiles,
/// such as those of a clock network, are left out.
pub struct RouteSearch<'o, 'd>(Search<&'o Occupancy<'d>>);

impl<'o, 'd> RouteSearch<'o, 'd> {
    /// Searches from the net that `source` drives in `occupancy`. Fails if no route
    /// has `max_pips` or fewer.
    pub fn new(
        source: NodeId,
        sink: NodeId,
        occupancy: &'o Occupancy<'d>,
        max_pips: usize,
    ) -> Result<Self, Unroutable> {
        let mut start = occupancy
            .reached
            .get(&source)
            .map_or_else(|| vec![source], |nodes| nodes.iter().copied().collect());
        if start.contains(&sink) {
            return Err(Unroutable::AlreadyReached);
        }
        if let Some(driver) = occupancy.drivers.get(&sink) {
            return Err(Unroutable::AlreadyDriven {
                driver: driver.clone(),
            });
        }
        if occupancy.is_prohibited(sink) {
            return Err(Unroutable::Prohibited);
        }
        start.sort_unstable();
        Search::new(occupancy, &start, false, sink, max_pips)
            .map(Self)
            .ok_or(Unroutable::TooLong { max_pips })
    }

    /// Every route with the fewest PIPs, each in order from the net to the sink.
    /// The iterator borrows the occupancy but not the search.
    pub fn routes(&self) -> impl Iterator<Item = Vec<PipId>> + use<'o, 'd> {
        self.0.paths()
    }
}

/// The PIPs from a node back to the start of a wave, depth first.
struct Retrace<S> {
    space: S,
    wave: Arc<Wave>,
    frames: Vec<std::vec::IntoIter<(PipId, NodeId)>>,
    path: Vec<PipId>,
    at_start: bool,
}

impl<S: Space> Retrace<S> {
    fn new(space: S, wave: Arc<Wave>, node: NodeId) -> Self {
        let at_start = wave.distances[&node] == 0;
        let mut retrace = Self {
            space,
            wave,
            frames: Vec::new(),
            path: Vec::new(),
            at_start,
        };
        if !retrace.at_start {
            retrace.frames.push(retrace.closer(node));
        }
        retrace
    }

    fn closer(&self, node: NodeId) -> std::vec::IntoIter<(PipId, NodeId)> {
        let (device, distances) = (self.space.device(), &self.wave.distances);
        let back = self.wave.direction.back();
        let closer = pips(device, back, node).into_iter().filter_map(|pip| {
            let other = far_node(device, back, pip);
            let is_closer = distances.get(&other)? + 1 == distances[&node];
            (is_closer && self.space.is_free(pip)).then_some((pip, other))
        });
        closer.collect::<Vec<_>>().into_iter()
    }
}

impl<S: Space> Iterator for Retrace<S> {
    type Item = Vec<PipId>;

    fn next(&mut self) -> Option<Vec<PipId>> {
        if self.at_start {
            self.at_start = false;
            return Some(Vec::new());
        }
        while let Some(frame) = self.frames.last_mut() {
            let Some((pip, other)) = frame.next() else {
                self.frames.pop();
                self.path.pop();
                continue;
            };
            self.path.push(pip);
            if self.wave.distances[&other] == 0 {
                let path = self.path.clone();
                self.path.pop();
                return Some(path);
            }
            let next = self.closer(other);
            self.frames.push(next);
        }
        None
    }
}
