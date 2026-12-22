use crate::{Device, NodeId, Occupancy, PipId, WireDriver};
use std::collections::HashMap;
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

#[derive(Clone, Copy)]
enum Direction {
    Downhill,
    Uphill,
}

/// A breadth-first search from one end of a route.
struct Wave {
    direction: Direction,
    depth: usize,
    front: Vec<NodeId>,
    distance: HashMap<NodeId, usize>,
}

impl Wave {
    fn new(start: impl IntoIterator<Item = NodeId>, direction: Direction) -> Self {
        let mut front: Vec<_> = start.into_iter().collect();
        front.sort_unstable();
        Self {
            direction,
            depth: 0,
            distance: front.iter().map(|&node| (node, 0)).collect(),
            front,
        }
    }
}

fn steps(device: &Device, direction: Direction, node: NodeId) -> Vec<(PipId, NodeId)> {
    let pips = match direction {
        Direction::Downhill => device.downhill(node),
        Direction::Uphill => device.uphill(node),
    };
    pips.into_iter()
        .map(|pip| {
            let (source, destination) = device.endpoints(pip);
            let far = match direction {
                Direction::Downhill => destination,
                Direction::Uphill => source,
            };
            (pip, device.node(far))
        })
        .collect()
}

/// The search for every route with the fewest PIPs from a net to a sink. A route may
/// start anywhere that the net already reaches. PIPs that need features in other tiles,
/// such as those of a clock network, are left out.
pub struct RouteSearch<'o, 'd> {
    occupancy: &'o Occupancy<'d>,
    down: Arc<Wave>,
    up: Arc<Wave>,
    meeting: Vec<NodeId>,
}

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
        let mut down = Wave::new(start, Direction::Downhill);
        let mut up = Wave::new([sink], Direction::Uphill);
        let mut meeting = Vec::new();
        while meeting.is_empty() {
            if down.depth + up.depth == max_pips || down.front.is_empty() || up.front.is_empty() {
                return Err(Unroutable::TooLong { max_pips });
            }
            let (near, far) = if down.front.len() <= up.front.len() {
                (&mut down, &up)
            } else {
                (&mut up, &down)
            };
            near.depth += 1;
            let mut front = Vec::new();
            for &node in &near.front {
                for (pip, other) in steps(occupancy.device, near.direction, node) {
                    if !near.distance.contains_key(&other) && search_usable(occupancy, pip) {
                        near.distance.insert(other, near.depth);
                        front.push(other);
                    }
                }
            }
            near.front = front;
            meeting = (near.front.iter().copied())
                .filter(|node| far.distance.contains_key(node))
                .collect();
        }
        Ok(Self {
            occupancy,
            down: Arc::new(down),
            up: Arc::new(up),
            meeting,
        })
    }

    /// Every route with the fewest PIPs, each in order from the net to the sink.
    /// The iterator borrows the occupancy but not the search.
    pub fn routes(&self) -> impl Iterator<Item = Vec<PipId>> + use<'o, 'd> {
        let (occupancy, down, up) = (self.occupancy, self.down.clone(), self.up.clone());
        self.meeting.clone().into_iter().flat_map(move |node| {
            let up = up.clone();
            Retrace::new(occupancy, down.clone(), Direction::Uphill, node).flat_map(move |head| {
                Retrace::new(occupancy, up.clone(), Direction::Downhill, node)
                    .map(move |tail| head.iter().rev().chain(&tail).copied().collect())
            })
        })
    }
}

fn search_usable(occupancy: &Occupancy<'_>, pip: PipId) -> bool {
    !occupancy.device.needs_other_tiles(pip) && occupancy.is_free(pip)
}

/// The PIPs from a node back to the start of a wave, depth first.
struct Retrace<'o, 'd> {
    occupancy: &'o Occupancy<'d>,
    wave: Arc<Wave>,
    back: Direction,
    frames: Vec<std::vec::IntoIter<(PipId, NodeId)>>,
    path: Vec<PipId>,
    at_start: bool,
}

impl<'o, 'd> Retrace<'o, 'd> {
    fn new(occupancy: &'o Occupancy<'d>, wave: Arc<Wave>, back: Direction, node: NodeId) -> Self {
        let at_start = wave.distance[&node] == 0;
        let mut retrace = Self {
            occupancy,
            wave,
            back,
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
        let distance = self.wave.distance[&node];
        let occupancy = self.occupancy;
        steps(occupancy.device, self.back, node)
            .into_iter()
            .filter(|&(pip, other)| {
                self.wave.distance.get(&other) == Some(&(distance - 1))
                    && search_usable(occupancy, pip)
            })
            .collect::<Vec<_>>()
            .into_iter()
    }
}

impl Iterator for Retrace<'_, '_> {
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
            if self.wave.distance[&other] == 0 {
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
