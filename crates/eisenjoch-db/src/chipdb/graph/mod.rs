//! The routing graph: nodes joined by pips. Arcs are grouped by the tile wire
//! their pips join, so a region test runs once per group. An arc stores only the
//! node at its far end. Its pip and timing class repeat from tile to tile, so
//! groups that agree on them share one run of [`PipClass`].

mod build;
mod bundles;
mod nodes;

use std::ops::Range;
use std::sync::Mutex;

use zerocopy::{FromBytes, FromZeros, Immutable, IntoBytes, KnownLayout};

use self::build::{build_arcs, BuiltArcs};
use self::nodes::Nodes;
use super::{ChipDb, PipId, TimingClass, WireId};

/// A routing node: every tile wire joined to one [canonical](himbaechel_chipdb::chipdb::ChipDb::canonical_wire)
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
}

/// The place of an arc's [`TimingClass`] in [`RoutingGraph::timing_classes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ArcClass(u16);

impl ArcClass {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    fn at(index: usize) -> Self {
        assert!(
            index < usize::from(u16::MAX),
            "a chipdb has fewer than 2^16 - 1 timing classes"
        );
        Self(index as u16)
    }
}

/// One pip and the node at its far end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipArc {
    pub pip: PipId,
    pub node: NodeId,
    pub class: ArcClass,
}

/// The pip of an arc, as an index into its tile's pips, and the arc's class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PipClass {
    pip: u16,
    class: ArcClass,
}

/// The arcs of one node whose pips sit in one tile.
#[derive(Clone, Copy, Debug)]
pub struct TileArcs<'a> {
    x: i16,
    y: i16,
    tile: i32,
    nodes: &'a [NodeId],
    pips: &'a [PipClass],
}

impl<'a> TileArcs<'a> {
    #[inline]
    pub fn tile_xy(&self) -> (i32, i32) {
        (i32::from(self.x), i32::from(self.y))
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = PipArc> + 'a {
        let tile = self.tile;
        let arcs = self.nodes.iter().zip(self.pips);
        arcs.map(move |(&node, &PipClass { pip, class })| PipArc {
            pip: PipId::new(tile, i32::from(pip)),
            node,
            class,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, FromZeros)]
struct PipTile {
    x: i16,
    y: i16,
    first_arc: u32,
    first_pip: u32,
}

/// How many tile groups and arcs a run of nodes has in one direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Extent {
    tiles: usize,
    arcs: usize,
}

impl Extent {
    #[inline]
    fn add(&mut self, arcs: usize) {
        self.tiles += usize::from(arcs > 0);
        self.arcs += arcs;
    }

    fn merge(&mut self, other: Self) {
        self.tiles += other.tiles;
        self.arcs += other.arcs;
    }
}

/// Every node's arcs in one direction.
#[derive(Debug, PartialEq, Eq)]
struct Arcs {
    first_tiles: Box<[u32]>,
    tiles: Box<[PipTile]>,
    nodes: Box<[NodeId]>,
}

/// The place in [`Arcs`] for the arcs of one run of nodes.
struct ArcsPart<'a> {
    first_tiles: std::slice::IterMut<'a, u32>,
    tiles: &'a mut [PipTile],
    nodes: &'a mut [NodeId],
    start: Extent,
    written: Extent,
}

impl ArcsPart<'_> {
    #[inline]
    fn open_node(&mut self) {
        let first_tile = self.first_tiles.next().expect("the part has this node");
        *first_tile = offset(self.start.tiles + self.written.tiles);
    }

    /// Write the arcs of the node opened last that join it at one wire of the
    /// tile at `(x, y)`: their far nodes, and where their pips start.
    #[inline]
    fn write(&mut self, (x, y): (i16, i16), nodes: &[NodeId], first_pip: u32) {
        let at = self.written;
        self.written.add(nodes.len());
        self.tiles[at.tiles] = PipTile {
            x,
            y,
            first_arc: offset(self.start.arcs + at.arcs),
            first_pip,
        };
        self.nodes[at.arcs..self.written.arcs].copy_from_slice(nodes);
    }
}

impl Arcs {
    /// Room for `nodes` nodes, of which the first ones have arcs, as many as
    /// `parts` counts. The others are closed already.
    fn with_room(nodes: usize, parts: &[(usize, Extent)]) -> Self {
        let connected: usize = parts.iter().map(|(nodes, _)| nodes).sum();
        let tiles = parts.iter().map(|(_, extent)| extent.tiles).sum();
        let arcs = parts.iter().map(|(_, extent)| extent.arcs).sum();
        let mut first_tiles = zeroed(nodes + 1);
        first_tiles[connected..].fill(offset(tiles));
        let mut pip_tiles: Box<[PipTile]> = zeroed(tiles + 1);
        pip_tiles[tiles].first_arc = offset(arcs);
        Self {
            first_tiles,
            tiles: pip_tiles,
            nodes: zeroed(arcs),
        }
    }

    fn split<'a>(&'a mut self, parts: &'a [(usize, Extent)]) -> impl Iterator<Item = ArcsPart<'a>> {
        let mut first_tiles = &mut *self.first_tiles;
        let mut tiles = &mut *self.tiles;
        let mut nodes = &mut *self.nodes;
        let mut start = Extent::default();
        parts.iter().map(move |&(count, extent)| {
            let room = "with_room made room for every part";
            let part = ArcsPart {
                first_tiles: first_tiles.split_off_mut(..count).expect(room).iter_mut(),
                tiles: tiles.split_off_mut(..extent.tiles).expect(room),
                nodes: nodes.split_off_mut(..extent.arcs).expect(room),
                start,
                written: Extent::default(),
            };
            start.tiles += extent.tiles;
            start.arcs += extent.arcs;
            part
        })
    }

    #[inline]
    fn of<'a>(
        &'a self,
        node: NodeId,
        width: i32,
        pips: &'a [PipClass],
    ) -> impl Iterator<Item = TileArcs<'a>> {
        let tiles =
            self.first_tiles[node.index()] as usize..self.first_tiles[node.index() + 1] as usize;
        tiles.map(move |index| {
            let PipTile {
                x,
                y,
                first_arc,
                first_pip,
            } = self.tiles[index];
            let nodes = &self.nodes[first_arc as usize..self.tiles[index + 1].first_arc as usize];
            TileArcs {
                x,
                y,
                tile: i32::from(y) * width + i32::from(x),
                nodes,
                pips: &pips[first_pip as usize..first_pip as usize + nodes.len()],
            }
        })
    }
}

fn zeroed<T: FromZeros>(len: usize) -> Box<[T]> {
    <[T]>::new_box_zeroed_with_elems(len).expect("the routing graph fits in memory")
}

#[inline]
fn offset(len: usize) -> u32 {
    u32::try_from(len).expect("a chipdb has fewer than 2^32 wires and pips")
}

/// `0..len` cut into contiguous parts, several for each core.
fn parts_of(len: usize) -> impl Iterator<Item = Range<usize>> {
    let step = len.div_ceil(cores() * 8).max(1);
    (0..len)
        .step_by(step)
        .map(move |start| start..(start + step).min(len))
}

fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, usize::from)
}

/// `work` over every item, in order. Runs on its own threads because a rayon
/// pool may run a job that waits for the graph being built. The caller works too,
/// so one core starts no thread, as WebAssembly needs.
fn on_every_core<I: Send, T: Send>(
    items: impl Iterator<Item = I> + Send,
    work: impl Fn(I) -> T + Sync,
) -> Vec<T> {
    let items = Mutex::new(items.enumerate());
    let next = || {
        let mut items = items
            .lock()
            .expect("no thread panics while it takes an item");
        items.next()
    };
    let worker = || {
        std::iter::from_fn(next)
            .map(|(index, item)| (index, work(item)))
            .collect::<Vec<_>>()
    };
    let mut done: Vec<(usize, T)> = std::thread::scope(|scope| {
        let workers: Vec<_> = (1..cores()).map(|_| scope.spawn(worker)).collect();
        let mut done = worker();
        for worker in workers {
            done.extend(worker.join().expect("a graph worker finishes"));
        }
        done
    });
    done.sort_unstable_by_key(|&(index, _)| index);
    done.into_iter().map(|(_, result)| result).collect()
}

/// Run `work` once per item in `items` concurrently (one thread per extra item,
/// caller takes the first item), returning results in input order.
fn run_groups<I: Send, T: Send>(items: Vec<I>, work: impl Fn(I) -> T + Sync) -> Vec<T> {
    let mut iter = items.into_iter();
    let Some(first) = iter.next() else {
        return Vec::new();
    };
    if iter.len() == 0 {
        return vec![work(first)];
    }
    std::thread::scope(|scope| {
        let handles: Vec<_> = iter.map(|item| scope.spawn(|| work(item))).collect();
        let mut results = Vec::with_capacity(handles.len() + 1);
        results.push(work(first));
        for handle in handles {
            results.push(handle.join().expect("a graph worker finishes"));
        }
        results
    })
}

/// The nodes of one chipdb and the pips between them. See [`ChipDb::routing_graph`].
#[derive(Debug, PartialEq, Eq)]
pub struct RoutingGraph {
    width: i32,
    nodes: Nodes,
    timing_classes: Box<[TimingClass]>,
    pips: Box<[PipClass]>,
    downhill: Arcs,
    uphill: Arcs,
}

impl RoutingGraph {
    pub(super) fn new(chipdb: &ChipDb) -> Self {
        let nodes = Nodes::new(chipdb);
        let BuiltArcs {
            timing_classes,
            pips,
            downhill,
            uphill,
        } = build_arcs(chipdb, &nodes);
        Self {
            width: chipdb.width(),
            nodes,
            timing_classes,
            pips,
            downhill,
            uphill,
        }
    }

    /// The number of nodes; ids run `0..nodes()`.
    #[inline]
    pub fn nodes(&self) -> usize {
        self.nodes.wires.len()
    }

    /// Every timing class an arc has, for tables indexed by [`ArcClass`].
    pub fn timing_classes(&self) -> &[TimingClass] {
        &self.timing_classes
    }

    /// The node any tile wire belongs to. Panics when the chipdb has no such wire.
    #[inline]
    pub fn node(&self, wire: WireId) -> NodeId {
        self.nodes.of(wire)
    }

    /// The node's [canonical](himbaechel_chipdb::chipdb::ChipDb::canonical_wire) wire.
    #[inline]
    pub fn wire(&self, node: NodeId) -> WireId {
        self.nodes.wires[node.index()]
    }

    /// The pips the node drives, each with the node it leads to.
    #[inline]
    pub fn downhill(&self, node: NodeId) -> impl Iterator<Item = TileArcs<'_>> {
        self.downhill.of(node, self.width, &self.pips)
    }

    /// The pips driving the node, each with the node it comes from.
    #[inline]
    pub fn uphill(&self, node: NodeId) -> impl Iterator<Item = TileArcs<'_>> {
        self.uphill.of(node, self.width, &self.pips)
    }

    /// [`Self::downhill`] of the node of `wire`, arc by arc.
    #[inline]
    pub fn downhill_of(&self, wire: WireId) -> impl Iterator<Item = PipArc> + '_ {
        self.downhill(self.node(wire)).flat_map(|arcs| arcs.iter())
    }

    /// [`Self::uphill`] of the node of `wire`, arc by arc.
    #[inline]
    pub fn uphill_of(&self, wire: WireId) -> impl Iterator<Item = PipArc> + '_ {
        self.uphill(self.node(wire)).flat_map(|arcs| arcs.iter())
    }
}

#[cfg(test)]
mod tests {
    use himbaechel_chipdb::chipdb::RawRecords;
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
                let class = |pip| chipdb.timing_class(pip);
                let driven = |pip| (pip, graph.node(chipdb.pip_dst_wire(pip)), class(pip));
                let driver = |pip| (pip, graph.node(chipdb.pip_src_wire(pip)), class(pip));
                down.extend(info.pips_downhill.get().iter().map(pip).map(driven));
                up.extend(info.pips_uphill.get().iter().map(pip).map(driver));
            });
            arcs += up.len();
            let flat = |tiles: Vec<TileArcs>| -> Vec<(PipId, NodeId, TimingClass)> {
                let in_tile = |arcs: &TileArcs| {
                    arcs.iter()
                        .all(|arc| chipdb.tile_xy(arc.pip.tile()) == arcs.tile_xy())
                };
                assert!(tiles.iter().all(in_tile));
                let arcs = tiles.iter().flat_map(TileArcs::iter);
                arcs.map(|arc| (arc.pip, arc.node, graph.timing_classes()[arc.class.index()]))
                    .collect()
            };
            assert_eq!(flat(graph.downhill(node).collect()), down);
            assert_eq!(flat(graph.uphill(node).collect()), up);
        }
        assert_eq!(arcs, chipdb.pips().count());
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
        let by_id: Vec<WireId> = graph.nodes.wires.to_vec();
        assert_eq!(by_id, [connected, isolated].concat());
    }
}
