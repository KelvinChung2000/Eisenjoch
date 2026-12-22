use crate::{Device, NodeId, Occupancy, PipId, WireDriver};
use hashbrown::HashTable;
use rustc_hash::FxBuildHasher;
use std::hash::BuildHasher;
use std::sync::Arc;
use thiserror::Error;

/// Why no route joins a net to a sink.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Unroutable {
    #[error("the net already reaches the sink")]
    AlreadyReached,
    #[error("{driver} already drives the sink")]
    AlreadyDriven { driver: WireDriver },
    #[error("the sink is reserved. Choose another sink, or change the `reserve`")]
    Reserved,
    #[error(
        "no route has {max_pips} PIPs or fewer. PIPs that need features in other tiles are not \
         searched"
    )]
    TooLong { max_pips: usize },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Direction {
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

    /// The near and the far end of a PIP from `source` to `destination`.
    pub(crate) fn order<T>(self, (source, destination): (T, T)) -> (T, T) {
        match self {
            Self::Downhill => (source, destination),
            Self::Uphill => (destination, source),
        }
    }
}

/// The parts of a device that a search may use. A search takes one path at `width` places at
/// once, so its state has a node for each place. A PIP is the one of the first place.
pub(crate) trait Space: Clone {
    fn width(&self) -> usize;

    fn device(&self) -> &Device;

    /// Adds the nodes at the far end of `pip` to `next`, unless `pip` is not free or does not
    /// touch `nodes` at each place.
    fn step(
        &self,
        direction: Direction,
        nodes: &[NodeId],
        pip: PipId,
        next: &mut Vec<NodeId>,
    ) -> bool;

    /// Whether `pip` leaves a tie-off that can start the route.
    fn is_tied(&self, pip: PipId) -> bool;
}

impl Space for &Occupancy<'_> {
    fn width(&self) -> usize {
        1
    }

    fn device(&self) -> &Device {
        self.device
    }

    fn step(&self, direction: Direction, _: &[NodeId], pip: PipId, next: &mut Vec<NodeId>) -> bool {
        let is_usable = !self.device.needs_other_tiles(pip) && self.is_free(pip);
        if is_usable {
            let (_, far) = direction.order(self.device.endpoints(pip));
            next.push(self.device.node(far));
        }
        is_usable
    }

    fn is_tied(&self, _: PipId) -> bool {
        false
    }
}

/// The states that a wave has reached, each with its distance from the start.
struct States {
    width: usize,
    nodes: Vec<NodeId>,
    distances: Vec<usize>,
    table: HashTable<usize>,
}

impl States {
    fn new(width: usize) -> Self {
        Self {
            width,
            nodes: Vec::new(),
            distances: Vec::new(),
            table: HashTable::new(),
        }
    }

    fn get(&self, state: usize) -> &[NodeId] {
        &self.nodes[state * self.width..][..self.width]
    }

    fn find(&self, nodes: &[NodeId]) -> Option<usize> {
        let hash = FxBuildHasher.hash_one(nodes);
        (self.table.find(hash, |&state| self.get(state) == nodes)).copied()
    }

    /// Returns the new state, or `None` if a wave reached it before.
    fn add(&mut self, nodes: &[NodeId], distance: usize) -> Option<usize> {
        if self.find(nodes).is_some() {
            return None;
        }
        let state = self.distances.len();
        self.nodes.extend_from_slice(nodes);
        self.distances.push(distance);
        let (all, width) = (&self.nodes, self.width);
        let hash = |&state: &usize| FxBuildHasher.hash_one(&all[state * width..][..width]);
        self.table.insert_unique(hash(&state), state, hash);
        Some(state)
    }
}

/// A breadth-first search from one end of a route.
struct Wave {
    direction: Direction,
    depth: usize,
    front: Vec<usize>,
    states: States,
}

impl Wave {
    fn new(width: usize, start: &[Vec<NodeId>], direction: Direction) -> Self {
        let mut states = States::new(width);
        Self {
            direction,
            depth: 0,
            front: (start.iter())
                .filter_map(|nodes| states.add(nodes, 0))
                .collect(),
            states,
        }
    }

    /// Goes one PIP further. Returns each state with a PIP from a tie-off.
    fn advance(&mut self, space: &impl Space) -> Vec<Meeting> {
        self.depth += 1;
        let mut tied = Vec::new();
        let mut next = Vec::with_capacity(self.states.width);
        for state in std::mem::take(&mut self.front) {
            let nodes = self.states.get(state).to_vec();
            for pip in pips(space.device(), self.direction, nodes[0]) {
                next.clear();
                if !space.step(self.direction, &nodes, pip, &mut next) {
                    continue;
                }
                if self.direction == Direction::Uphill && space.is_tied(pip) {
                    tied.push(Meeting::TieOff { pip, up: state });
                }
                self.front.extend(self.states.add(&next, self.depth));
            }
        }
        tied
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
    State { down: usize, up: usize },
    TieOff { pip: PipId, up: usize },
}

/// The search for every path with the fewest PIPs from one of several states to another.
pub(crate) struct Search<S> {
    space: S,
    down: Arc<Wave>,
    up: Arc<Wave>,
    meetings: Vec<Meeting>,
}

impl<S: Space> Search<S> {
    /// Searches from the states of `start` or, with `from_tie_off`, from a tie-off too.
    /// Returns `None` if no path has `max_pips` or fewer.
    pub(crate) fn new(
        space: S,
        start: &[Vec<NodeId>],
        from_tie_off: bool,
        sink: Vec<NodeId>,
        max_pips: usize,
    ) -> Option<Self> {
        let width = space.width();
        let mut down = Wave::new(width, start, Direction::Downhill);
        let mut up = Wave::new(width, &[sink], Direction::Uphill);
        let mut meetings = Vec::new();
        while meetings.is_empty() {
            let is_stuck = up.front.is_empty() || (down.front.is_empty() && !from_tie_off);
            if down.depth + up.depth == max_pips || is_stuck {
                return None;
            }
            let goes_down = !from_tie_off && down.front.len() <= up.front.len();
            meetings = if goes_down { &mut down } else { &mut up }.advance(&space);
            let near = if goes_down { &down } else { &up };
            meetings.extend(near.front.iter().filter_map(|&state| {
                let nodes = near.states.get(state);
                Some(Meeting::State {
                    down: down.states.find(nodes)?,
                    up: up.states.find(nodes)?,
                })
            }));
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
                Meeting::State { down: state, up } => {
                    (Some(Retrace::new(space.clone(), down.clone(), state)), up)
                }
                Meeting::TieOff { up, .. } => (None, up),
            };
            let tied = match meeting {
                Meeting::State { .. } => None,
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
        let start = occupancy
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
        if occupancy.is_reserved(sink) {
            return Err(Unroutable::Reserved);
        }
        let mut start: Vec<_> = start.into_iter().map(|node| vec![node]).collect();
        start.sort_unstable();
        Search::new(occupancy, &start, false, vec![sink], max_pips)
            .map(Self)
            .ok_or(Unroutable::TooLong { max_pips })
    }

    /// Every route with the fewest PIPs, each in order from the net to the sink.
    /// The iterator borrows the occupancy but not the search.
    pub fn routes(&self) -> impl Iterator<Item = Vec<PipId>> + use<'o, 'd> {
        self.0.paths()
    }
}

/// The PIPs from a state back to the start of a wave, depth first.
struct Retrace<S> {
    space: S,
    wave: Arc<Wave>,
    frames: Vec<std::vec::IntoIter<(PipId, usize)>>,
    path: Vec<PipId>,
    at_start: bool,
}

impl<S: Space> Retrace<S> {
    fn new(space: S, wave: Arc<Wave>, state: usize) -> Self {
        let at_start = wave.states.distances[state] == 0;
        let mut retrace = Self {
            space,
            wave,
            frames: Vec::new(),
            path: Vec::new(),
            at_start,
        };
        if !retrace.at_start {
            retrace.frames.push(retrace.closer(state));
        }
        retrace
    }

    fn closer(&self, state: usize) -> std::vec::IntoIter<(PipId, usize)> {
        let states = &self.wave.states;
        let back = self.wave.direction.back();
        let nodes = states.get(state);
        let mut next = Vec::with_capacity(states.width);
        let mut found = Vec::new();
        for pip in pips(self.space.device(), back, nodes[0]) {
            next.clear();
            if self.space.step(back, nodes, pip, &mut next)
                && let Some(other) = states.find(&next)
                && states.distances[other] + 1 == states.distances[state]
            {
                found.push((pip, other));
            }
        }
        found.into_iter()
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
            if self.wave.states.distances[other] == 0 {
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
