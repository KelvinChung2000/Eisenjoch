//! The routing graph: nodes joined by pips, flattened out of the per-tile-type
//! tables so that walking a node's arcs reads two arrays instead of following
//! node shapes. Arcs are grouped by the tile their pip sits in, so a region
//! test runs once per group.

use std::ops::Range;
use std::sync::atomic::{AtomicUsize, Ordering};

use zerocopy::{FromBytes, Immutable, IntoBytes, KnownLayout};

use super::ids::TileOffsets;
use super::{ChipDb, PipId, WireId};

/// A routing node: every tile wire joined to one [canonical](ChipDb::canonical_wire)
/// wire. Nodes with arcs come first, then those without, each part in order of
/// their canonical wires.
#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    FromBytes,
    IntoBytes,
    Immutable,
    KnownLayout,
)]
#[repr(transparent)]
pub struct NodeId(u32);

impl NodeId {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }

    #[inline]
    pub const fn from_raw(raw: u32) -> Self {
        Self(raw)
    }

    fn at(index: usize) -> Self {
        Self(offset(index))
    }
}

/// One pip and the node at its far end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipArc {
    pub pip: PipId,
    pub node: NodeId,
}

/// The arcs of one node whose pips sit in one tile.
#[derive(Clone, Copy, Debug)]
pub struct TileArcs<'a> {
    x: i16,
    y: i16,
    tile: i32,
    first: usize,
    nodes: &'a [NodeId],
    pips: &'a [u16],
}

impl<'a> TileArcs<'a> {
    #[inline]
    pub fn tile_xy(&self) -> (i32, i32) {
        (i32::from(self.x), i32::from(self.y))
    }

    #[inline]
    pub fn nodes(&self) -> &'a [NodeId] {
        self.nodes
    }

    /// Where these arcs lie among all arcs of their direction, to index a
    /// column that holds one value per arc.
    #[inline]
    pub fn range(&self) -> Range<usize> {
        self.first..self.first + self.nodes.len()
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = PipArc> + 'a {
        let tile = self.tile;
        self.nodes
            .iter()
            .zip(self.pips)
            .map(move |(&node, &pip)| PipArc {
                pip: PipId::new(tile, i32::from(pip)),
                node,
            })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PipTile {
    x: i16,
    y: i16,
    first_arc: u32,
}

/// Every node's arcs in one direction.
#[derive(Debug, Default, PartialEq, Eq)]
struct Arcs {
    first_tiles: Vec<u32>,
    tiles: Vec<PipTile>,
    nodes: Vec<NodeId>,
    pips: Vec<u16>,
}

impl Arcs {
    fn close(&mut self) {
        self.tiles.push(PipTile {
            x: 0,
            y: 0,
            first_arc: offset(self.nodes.len()),
        });
    }

    fn open_node(&mut self) {
        self.first_tiles.push(offset(self.tiles.len()));
    }

    /// Append the arcs of the node opened last whose pips sit at `(x, y)`.
    fn extend(&mut self, (x, y): (i16, i16), arcs: impl Iterator<Item = (NodeId, u16)>) {
        let continues = self.first_tiles.last() != Some(&offset(self.tiles.len()))
            && self
                .tiles
                .last()
                .is_some_and(|tile| (tile.x, tile.y) == (x, y));
        if !continues {
            self.tiles.push(PipTile {
                x,
                y,
                first_arc: offset(self.nodes.len()),
            });
        }
        for (node, pip) in arcs {
            self.nodes.push(node);
            self.pips.push(pip);
        }
    }

    fn append(&mut self, part: Self) {
        let (tiles, arcs) = (offset(self.tiles.len()), offset(self.nodes.len()));
        self.first_tiles
            .extend(part.first_tiles.iter().map(|first| tiles + first));
        self.tiles.extend(part.tiles.iter().map(|tile| PipTile {
            first_arc: arcs + tile.first_arc,
            ..*tile
        }));
        self.nodes.extend_from_slice(&part.nodes);
        self.pips.extend_from_slice(&part.pips);
    }

    /// The parts joined in order, with an empty entry for each of the
    /// `isolated` nodes that follow them.
    fn joined(parts: Vec<Self>, isolated: usize) -> Self {
        let total = |len: fn(&Self) -> usize| parts.iter().map(len).sum::<usize>();
        let mut all = Self {
            first_tiles: Vec::with_capacity(total(|part| part.first_tiles.len()) + isolated + 1),
            tiles: Vec::with_capacity(total(|part| part.tiles.len()) + 1),
            nodes: Vec::with_capacity(total(|part| part.nodes.len())),
            pips: Vec::with_capacity(total(|part| part.pips.len())),
        };
        for part in parts {
            all.append(part);
        }
        for _ in 0..=isolated {
            all.open_node();
        }
        all.close();
        all
    }

    #[inline]
    fn of(&self, node: NodeId, width: i32) -> impl Iterator<Item = TileArcs<'_>> {
        let tiles =
            self.first_tiles[node.index()] as usize..self.first_tiles[node.index() + 1] as usize;
        tiles.map(move |index| {
            let PipTile { x, y, first_arc } = self.tiles[index];
            let first = first_arc as usize;
            let arcs = first..self.tiles[index + 1].first_arc as usize;
            TileArcs {
                x,
                y,
                tile: i32::from(y) * width + i32::from(x),
                first,
                nodes: &self.nodes[arcs.clone()],
                pips: &self.pips[arcs],
            }
        })
    }
}

fn offset(len: usize) -> u32 {
    u32::try_from(len).expect("a chipdb has fewer than 2^32 wires and pips")
}

/// `work` over contiguous parts of `0..len`, in order. Runs on its own threads
/// because a rayon pool may run a job that waits for the graph being built.
fn in_parts<T: Send>(len: usize, work: impl Fn(Range<usize>) -> T + Sync) -> Vec<T> {
    let threads = std::thread::available_parallelism().map_or(1, usize::from);
    let step = len.div_ceil(threads * 8).max(1);
    let next = AtomicUsize::new(0);
    let worker = || {
        let mut done = Vec::new();
        loop {
            let start = next.fetch_add(step, Ordering::Relaxed);
            if start >= len {
                return done;
            }
            done.push((start, work(start..(start + step).min(len))));
        }
    };
    let mut parts: Vec<(usize, T)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads).map(|_| scope.spawn(worker)).collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("a graph worker finishes"))
            .collect()
    });
    parts.sort_unstable_by_key(|&(start, _)| start);
    parts.into_iter().map(|(_, part)| part).collect()
}

/// The canonical wires found in one run of tiles.
#[derive(Default)]
struct Roots {
    root_of_wire: Vec<u32>,
    connected: Vec<WireId>,
    isolated: Vec<WireId>,
}

/// The nodes of one chipdb and the pips between them. See [`ChipDb::routing_graph`].
#[derive(Debug, PartialEq, Eq)]
pub struct RoutingGraph {
    width: i32,
    tile_wires: TileOffsets,
    node_of_wire: Box<[NodeId]>,
    wires: Box<[WireId]>,
    downhill: Arcs,
    uphill: Arcs,
}

impl RoutingGraph {
    pub(super) fn new(chipdb: &ChipDb) -> Self {
        let tile_wires = TileOffsets::new(chipdb.tile_wire_counts());
        let flat = |wire: WireId| tile_wires.flat(wire.tile(), wire.index());
        let has_arcs = |wire| {
            let mut has_arcs = false;
            chipdb.node_members_cb(wire, |member| {
                let info = chipdb.wire_info(member);
                has_arcs |= !info.pips_downhill.is_empty() || !info.pips_uphill.is_empty();
            });
            has_arcs
        };
        let roots = in_parts(tile_wires.tiles(), |tiles| {
            let mut roots = Roots::default();
            for tile in tiles {
                for wire in chipdb.wires_of_tile(tile) {
                    let root = chipdb.canonical_wire(wire);
                    roots.root_of_wire.push(flat(root));
                    if root == wire {
                        match has_arcs(wire) {
                            true => roots.connected.push(wire),
                            false => roots.isolated.push(wire),
                        }
                    }
                }
            }
            roots
        });
        let wires: Box<[WireId]> = roots
            .iter()
            .flat_map(|part| &part.connected)
            .chain(roots.iter().flat_map(|part| &part.isolated))
            .copied()
            .collect();
        let connected = roots.iter().map(|part| part.connected.len()).sum();
        let mut node_of_root = vec![NodeId(u32::MAX); tile_wires.len()];
        for (index, &wire) in wires.iter().enumerate() {
            node_of_root[flat(wire) as usize] = NodeId::at(index);
        }
        let node_of_wire: Box<[NodeId]> = roots
            .iter()
            .flat_map(|part| &part.root_of_wire)
            .map(|&root| node_of_root[root as usize])
            .collect();
        drop((node_of_root, roots));

        let node = |wire| node_of_wire[flat(wire) as usize];
        let parts = in_parts(connected, |nodes| {
            let (mut downhill, mut uphill) = (Arcs::default(), Arcs::default());
            for &wire in &wires[nodes] {
                downhill.open_node();
                uphill.open_node();
                chipdb.node_members_cb(wire, |member| {
                    let info = chipdb.wire_info(member);
                    let (x, y) = chipdb.tile_xy(member.tile());
                    let xy = (
                        i16::try_from(x).expect("a tile x fits i16"),
                        i16::try_from(y).expect("a tile y fits i16"),
                    );
                    let arc = |index: i32, far: fn(&ChipDb, PipId) -> WireId| {
                        let pip = PipId::new(member.tile(), index);
                        let index = u16::try_from(index).expect("a pip index fits u16");
                        (node(far(chipdb, pip)), index)
                    };
                    let down = info.pips_downhill.get();
                    if !down.is_empty() {
                        let far = ChipDb::pip_dst_tile_wire;
                        downhill.extend(xy, down.iter().map(|&index| arc(index, far)));
                    }
                    let up = info.pips_uphill.get();
                    if !up.is_empty() {
                        let far = ChipDb::pip_src_tile_wire;
                        uphill.extend(xy, up.iter().map(|&index| arc(index, far)));
                    }
                });
            }
            (downhill, uphill)
        });
        let (downhill, uphill): (Vec<Arcs>, Vec<Arcs>) = parts.into_iter().unzip();
        let isolated = wires.len() - connected;
        let downhill = Arcs::joined(downhill, isolated);
        let uphill = Arcs::joined(uphill, isolated);
        assert_eq!(
            downhill.nodes.len(),
            uphill.nodes.len(),
            "every pip leaves one node and enters one node"
        );
        Self {
            width: chipdb.width(),
            tile_wires,
            node_of_wire,
            wires,
            downhill,
            uphill,
        }
    }

    /// The number of nodes; ids run `0..nodes()`.
    #[inline]
    pub fn nodes(&self) -> usize {
        self.wires.len()
    }

    /// The number of arcs in each direction.
    pub fn arcs(&self) -> usize {
        self.uphill.nodes.len()
    }

    /// The node any tile wire belongs to. Panics when the chipdb has no such wire.
    #[inline]
    pub fn node(&self, wire: WireId) -> NodeId {
        self.node_of_wire[self.tile_wires.flat(wire.tile(), wire.index()) as usize]
    }

    /// The node's [canonical](ChipDb::canonical_wire) wire.
    #[inline]
    pub fn wire(&self, node: NodeId) -> WireId {
        self.wires[node.index()]
    }

    /// The pips the node drives, each with the node it leads to.
    #[inline]
    pub fn downhill(&self, node: NodeId) -> impl Iterator<Item = TileArcs<'_>> {
        self.downhill.of(node, self.width)
    }

    /// The pips driving the node, each with the node it comes from.
    #[inline]
    pub fn uphill(&self, node: NodeId) -> impl Iterator<Item = TileArcs<'_>> {
        self.uphill.of(node, self.width)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    fn load(fixture: &str) -> ChipDb {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../eisenjoch/tests/fixtures")
            .join(fixture);
        ChipDb::from_bytes(&std::fs::read(path).expect("the fixture is readable"))
            .expect("the fixture is a chip database")
    }

    #[rstest]
    #[case::multi_tile_nodes("example.bin")]
    #[case::fabulous("fabulous.bin")]
    fn the_graph_lists_every_pip_of_every_node_in_member_order(#[case] fixture: &str) {
        let chipdb = load(fixture);
        let graph = chipdb.routing_graph();
        let mut arcs = 0;
        for wire in chipdb.tile_wires() {
            let node = graph.node(wire);
            assert_eq!(graph.wire(node), chipdb.canonical_wire(wire));
            if graph.wire(node) != wire {
                continue;
            }
            let (mut down, mut up) = (Vec::new(), Vec::new());
            chipdb.node_members_cb(wire, |member| {
                let info = chipdb.wire_info(member);
                let pip = |&index: &i32| PipId::new(member.tile(), index);
                down.extend(info.pips_downhill.get().iter().map(pip).map(|pip| PipArc {
                    pip,
                    node: graph.node(chipdb.pip_dst_wire(pip)),
                }));
                up.extend(info.pips_uphill.get().iter().map(pip).map(|pip| PipArc {
                    pip,
                    node: graph.node(chipdb.pip_src_wire(pip)),
                }));
            });
            arcs += up.len();
            let flat = |tiles: Vec<TileArcs>| -> Vec<PipArc> {
                let in_tile = |arcs: &TileArcs| {
                    arcs.iter()
                        .all(|arc| chipdb.tile_xy(arc.pip.tile()) == arcs.tile_xy())
                };
                assert!(tiles.iter().all(in_tile));
                tiles.iter().flat_map(TileArcs::iter).collect()
            };
            assert_eq!(flat(graph.downhill(node).collect()), down);
            assert_eq!(flat(graph.uphill(node).collect()), up);
        }
        assert_eq!(graph.arcs(), arcs);
        assert_eq!(graph.arcs(), chipdb.pips().count());
    }

    #[test]
    fn nodes_with_arcs_come_first_and_each_part_keeps_wire_order() {
        let chipdb = load("example.bin");
        let graph = chipdb.routing_graph();
        let has_arcs = |&wire: &WireId| {
            let node = graph.node(wire);
            graph.downhill(node).chain(graph.uphill(node)).count() > 0
        };
        let (connected, isolated): (Vec<_>, Vec<_>) = chipdb.wires().partition(has_arcs);
        assert!(!connected.is_empty() && !isolated.is_empty());
        let by_id: Vec<WireId> = graph.wires.to_vec();
        assert_eq!(by_id, [connected, isolated].concat());
    }
}
