//! Distances of the nodes one search reached, packed small enough to keep for every sink.

use super::cost_to_go::Radius;
use crate::chipdb::NodeId;
use crate::common::DelayT;

/// `(distance, node)` packed so that integer order is the Dijkstra pop order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct NodeEntry(u64);

impl NodeEntry {
    pub(super) fn new(distance: DelayT, node: NodeId) -> Self {
        let distance = u32::try_from(distance).expect("a distance is non-negative");
        Self((u64::from(distance) << 32) | u64::from(node.raw()))
    }

    pub(super) fn distance(self) -> DelayT {
        (self.0 >> 32) as DelayT
    }

    pub(super) fn node(self) -> NodeId {
        NodeId::from_raw(self.0 as u32)
    }
}

/// Distances of one sink in 16 bits when the largest fits, else in 32.
enum Distances {
    Narrow(Vec<u16>),
    Wide(Vec<DelayT>),
}

impl Default for Distances {
    fn default() -> Self {
        Self::Narrow(Vec::new())
    }
}

impl Distances {
    fn with_capacity(capacity: usize, narrow: bool) -> Self {
        match narrow {
            true => Self::Narrow(Vec::with_capacity(capacity)),
            false => Self::Wide(Vec::with_capacity(capacity)),
        }
    }

    fn push(&mut self, distance: DelayT) {
        match self {
            Self::Narrow(distances) => distances
                .push(u16::try_from(distance).expect("a narrow store holds only 16-bit distances")),
            Self::Wide(distances) => distances.push(distance),
        }
    }

    fn is_narrow(&self) -> bool {
        matches!(self, Self::Narrow(_))
    }

    fn least(&self) -> Option<DelayT> {
        match self {
            Self::Narrow(distances) => distances.iter().min().copied().map(DelayT::from),
            Self::Wide(distances) => distances.iter().min().copied(),
        }
    }

    fn get(&self, index: usize) -> DelayT {
        match self {
            Self::Narrow(distances) => DelayT::from(distances[index]),
            Self::Wide(distances) => distances[index],
        }
    }
}

/// Distances in node order. Nodes that share their top 16 bits form
/// one group, so an entry keeps only its low 16 bits; both levels bisect.
#[derive(Default)]
pub(super) struct NodeDistances {
    group_highs: Box<[u16]>,
    group_ends: Box<[u32]>,
    lows: Box<[u16]>,
    distances: Distances,
}

fn split(node: NodeId) -> (u16, u16) {
    ((node.raw() >> 16) as u16, node.raw() as u16)
}

fn join(high: u16, low: u16) -> NodeId {
    NodeId::from_raw((u32::from(high) << 16) | u32::from(low))
}

impl NodeDistances {
    pub(super) fn len(&self) -> usize {
        self.lows.len()
    }

    fn group(&self, group: usize) -> std::ops::Range<usize> {
        let start = group
            .checked_sub(1)
            .map_or(0, |previous| self.group_ends[previous]);
        start as usize..self.group_ends[group] as usize
    }

    pub(super) fn get(&self, node: NodeId) -> Option<DelayT> {
        let (high, low) = split(node);
        let group = self.group(self.group_highs.binary_search(&high).ok()?);
        let offset = self.lows[group.clone()].binary_search(&low).ok()?;
        Some(self.distances.get(group.start + offset))
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (NodeId, DelayT)> + '_ {
        self.group_highs
            .iter()
            .enumerate()
            .flat_map(move |(group, &high)| {
                self.group(group)
                    .map(move |index| (join(high, self.lows[index]), self.distances.get(index)))
            })
    }

    /// The least of `limit` and d + `potential` of every node held.
    pub(super) fn least_key(&self, limit: DelayT, potential: impl Fn(NodeId) -> DelayT) -> DelayT {
        match &self.distances {
            Distances::Narrow(distances) => self.least_key_of(distances, limit, potential),
            Distances::Wide(distances) => self.least_key_of(distances, limit, potential),
        }
    }

    fn least_key_of<D: Copy + Into<DelayT>>(
        &self,
        distances: &[D],
        limit: DelayT,
        potential: impl Fn(NodeId) -> DelayT,
    ) -> DelayT {
        let mut least = limit;
        for (group, &high) in self.group_highs.iter().enumerate() {
            let members = self.group(group);
            for (&low, &distance) in self.lows[members.clone()].iter().zip(&distances[members]) {
                let distance = distance.into();
                if distance < least {
                    least = least.min(distance + potential(join(high, low)));
                }
            }
        }
        least
    }

    /// The least distance held, or `Exhausted` when none is.
    pub(super) fn radius(&self) -> Radius {
        self.distances
            .least()
            .map_or(Radius::Exhausted, Radius::Open)
    }

    /// This store with `fresh` merged in, every array allocated at its final
    /// length. Panics if `fresh` holds a node already stored.
    pub(super) fn merged(&self, fresh: &mut [(NodeId, DelayT)]) -> Self {
        radsort::sort_by_key(fresh, |&(node, _)| node.raw());
        let len = self.len() + fresh.len();
        let narrow = self.distances.is_narrow()
            && fresh
                .iter()
                .all(|&(_, distance)| u16::try_from(distance).is_ok());
        let mut group_highs: Vec<u16> = Vec::new();
        let mut group_ends = Vec::new();
        let mut lows = Vec::with_capacity(len);
        let mut distances = Distances::with_capacity(len, narrow);
        let end_of = |lows: &Vec<u16>| {
            u32::try_from(lows.len()).expect("a sink settles fewer than 2^32 nodes")
        };
        let mut stored = self.iter().peekable();
        let mut fresh = fresh.iter().copied().peekable();
        while let Some((node, distance)) = match (stored.peek(), fresh.peek()) {
            (Some(&(old, _)), Some(&(new, _))) => {
                assert_ne!(old, new, "a node settles once per sink");
                match old < new {
                    true => stored.next(),
                    false => fresh.next(),
                }
            }
            (Some(_), None) => stored.next(),
            (None, _) => fresh.next(),
        } {
            let (high, low) = split(node);
            if group_highs.last() != Some(&high) {
                if !group_highs.is_empty() {
                    group_ends.push(end_of(&lows));
                }
                group_highs.push(high);
            }
            lows.push(low);
            distances.push(distance);
        }
        if !group_highs.is_empty() {
            group_ends.push(end_of(&lows));
        }
        Self {
            group_highs: group_highs.into_boxed_slice(),
            group_ends: group_ends.into_boxed_slice(),
            lows: lows.into_boxed_slice(),
            distances,
        }
    }

    #[cfg(feature = "router-profile")]
    pub(super) fn retained_bytes(&self) -> usize {
        let distances = match &self.distances {
            Distances::Narrow(distances) => size_of_val(&distances[..]),
            Distances::Wide(distances) => size_of_val(&distances[..]),
        };
        size_of_val(&*self.group_highs)
            + size_of_val(&*self.group_ends)
            + size_of_val(&*self.lows)
            + distances
    }
}
