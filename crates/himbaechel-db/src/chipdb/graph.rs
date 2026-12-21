//! The routing graph: nodes joined by pips, flattened out of the per-tile-type
//! tables so that walking a node's arcs reads one array instead of following
//! node shapes. Arcs are grouped by the tile their pip sits in, so a region
//! test runs once per group. Each arc carries its timing class, so a delay is
//! one lookup in a table with an entry per class.

use std::ops::Range;
use std::sync::Mutex;

use rustc_hash::{FxHashMap, FxHashSet};
use zerocopy::{FromBytes, FromZeros, Immutable, IntoBytes, KnownLayout};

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

/// The chipdb timing indices a pip's delay depends on at any speed grade: the
/// pip's own and that of the node it drives, each negative where it has none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TimingClass {
    pub pip: i32,
    pub node: i32,
}

/// The place of an arc's [`TimingClass`] in [`RoutingGraph::timing_classes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, FromZeros)]
pub struct ArcClass(u16);

impl ArcClass {
    #[inline]
    pub const fn index(self) -> usize {
        self.0 as usize
    }

    fn at(index: usize) -> Self {
        Self(u16::try_from(index).expect("a chipdb has fewer than 2^16 timing classes"))
    }
}

/// One pip and the node at its far end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipArc {
    pub pip: PipId,
    pub node: NodeId,
    pub class: ArcClass,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, FromZeros)]
struct TileArc {
    node: NodeId,
    pip: u16,
    class: ArcClass,
}

/// The arcs of one node whose pips sit in one tile.
#[derive(Clone, Copy, Debug)]
pub struct TileArcs<'a> {
    x: i16,
    y: i16,
    tile: i32,
    arcs: &'a [TileArc],
}

impl<'a> TileArcs<'a> {
    #[inline]
    pub fn tile_xy(&self) -> (i32, i32) {
        (i32::from(self.x), i32::from(self.y))
    }

    #[inline]
    pub fn iter(&self) -> impl Iterator<Item = PipArc> + 'a {
        let tile = self.tile;
        self.arcs
            .iter()
            .map(move |&TileArc { node, pip, class }| PipArc {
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
}

/// How many tile groups and arcs a run of nodes has in one direction.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Extent {
    tiles: usize,
    arcs: usize,
}

/// The extent of the pips passed so far. Consecutive pips of one node in one
/// tile share a group.
#[derive(Debug, Default)]
struct Cursor {
    extent: Extent,
    tile: Option<i32>,
}

impl Cursor {
    fn open_node(&mut self) {
        self.tile = None;
    }

    /// Pass `arcs` pips of `tile`; true if they start a group.
    fn pass(&mut self, tile: i32, arcs: usize) -> bool {
        let starts = arcs > 0 && self.tile != Some(tile);
        if starts {
            self.extent.tiles += 1;
            self.tile = Some(tile);
        }
        self.extent.arcs += arcs;
        starts
    }
}

/// Every node's arcs in one direction.
#[derive(Debug, PartialEq, Eq)]
struct Arcs {
    first_tiles: Box<[u32]>,
    tiles: Box<[PipTile]>,
    arcs: Box<[TileArc]>,
}

/// The place in [`Arcs`] for the arcs of one run of nodes.
struct ArcsPart<'a> {
    first_tiles: std::slice::IterMut<'a, u32>,
    tiles: &'a mut [PipTile],
    arcs: &'a mut [TileArc],
    start: Extent,
    cursor: Cursor,
}

impl ArcsPart<'_> {
    fn open_node(&mut self) {
        let first_tile = self.first_tiles.next().expect("the part has this node");
        *first_tile = offset(self.start.tiles + self.cursor.extent.tiles);
        self.cursor.open_node();
    }

    /// Write the arcs of the node opened last whose pips sit in `tile` at `(x, y)`.
    fn write(
        &mut self,
        tile: i32,
        (x, y): (i16, i16),
        arcs: impl ExactSizeIterator<Item = TileArc>,
    ) {
        let at = self.cursor.extent;
        if self.cursor.pass(tile, arcs.len()) {
            self.tiles[at.tiles] = PipTile {
                x,
                y,
                first_arc: offset(self.start.arcs + at.arcs),
            };
        }
        let slots = &mut self.arcs[at.arcs..self.cursor.extent.arcs];
        for (slot, arc) in slots.iter_mut().zip(arcs) {
            *slot = arc;
        }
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
            arcs: zeroed(arcs),
        }
    }

    fn split<'a>(&'a mut self, parts: &'a [(usize, Extent)]) -> impl Iterator<Item = ArcsPart<'a>> {
        let mut first_tiles = &mut *self.first_tiles;
        let mut tiles = &mut *self.tiles;
        let mut arcs = &mut *self.arcs;
        let mut start = Extent::default();
        parts.iter().map(move |&(nodes, extent)| {
            let room = "with_room made room for every part";
            let part = ArcsPart {
                first_tiles: first_tiles.split_off_mut(..nodes).expect(room).iter_mut(),
                tiles: tiles.split_off_mut(..extent.tiles).expect(room),
                arcs: arcs.split_off_mut(..extent.arcs).expect(room),
                start,
                cursor: Cursor::default(),
            };
            start.tiles += extent.tiles;
            start.arcs += extent.arcs;
            part
        })
    }

    #[inline]
    fn of(&self, node: NodeId, width: i32) -> impl Iterator<Item = TileArcs<'_>> {
        let tiles =
            self.first_tiles[node.index()] as usize..self.first_tiles[node.index() + 1] as usize;
        tiles.map(move |index| {
            let PipTile { x, y, first_arc } = self.tiles[index];
            let arcs = first_arc as usize..self.tiles[index + 1].first_arc as usize;
            TileArcs {
                x,
                y,
                tile: i32::from(y) * width + i32::from(x),
                arcs: &self.arcs[arcs],
            }
        })
    }
}

fn zeroed<T: FromZeros>(len: usize) -> Box<[T]> {
    <[T]>::new_box_zeroed_with_elems(len).expect("the routing graph fits in memory")
}

fn offset(len: usize) -> u32 {
    u32::try_from(len).expect("a chipdb has fewer than 2^32 wires and pips")
}

/// Numbers the wires of every tile consecutively, tile by tile.
#[derive(Debug, PartialEq, Eq)]
struct WireNumbers {
    starts: Box<[u32]>,
}

impl WireNumbers {
    fn new(counts: impl Iterator<Item = usize>) -> Self {
        let mut starts = vec![0u32];
        let mut total = 0u32;
        for count in counts {
            total = u32::try_from(count)
                .ok()
                .and_then(|count| total.checked_add(count))
                .expect("a chipdb has at most u32::MAX wires");
            starts.push(total);
        }
        Self {
            starts: starts.into_boxed_slice(),
        }
    }

    fn tiles(&self) -> usize {
        self.starts.len() - 1
    }

    #[inline]
    fn len(&self) -> usize {
        self.starts[self.starts.len() - 1] as usize
    }

    #[inline]
    fn number(&self, wire: WireId) -> u32 {
        let tile = usize::try_from(wire.tile()).expect("a tile is non-negative");
        let (start, end) = (self.starts[tile], self.starts[tile + 1]);
        let index = u32::try_from(wire.index()).expect("a wire index is non-negative");
        assert!(index < end - start, "wire {index} of tile {tile} exists");
        start + index
    }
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
/// pool may run a job that waits for the graph being built.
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
        let workers: Vec<_> = (0..cores()).map(|_| scope.spawn(worker)).collect();
        workers
            .into_iter()
            .flat_map(|worker| worker.join().expect("a graph worker finishes"))
            .collect()
    });
    done.sort_unstable_by_key(|&(index, _)| index);
    done.into_iter().map(|(_, result)| result).collect()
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
    wire_numbers: WireNumbers,
    node_of_wire: Box<[NodeId]>,
    wires: Box<[WireId]>,
    timing_classes: Box<[TimingClass]>,
    downhill: Arcs,
    uphill: Arcs,
}

impl RoutingGraph {
    pub(super) fn new(chipdb: &ChipDb) -> Self {
        let wire_numbers = WireNumbers::new(chipdb.tile_wire_counts());
        let number = |wire| wire_numbers.number(wire);
        let has_arcs = |wire| {
            let mut has_arcs = false;
            chipdb.node_members_cb(wire, |member| {
                let info = chipdb.wire_info(member);
                has_arcs |= !info.pips_downhill.is_empty() || !info.pips_uphill.is_empty();
            });
            has_arcs
        };
        let roots = on_every_core(parts_of(wire_numbers.tiles()), |tiles| {
            let mut roots = Roots::default();
            for tile in tiles {
                for wire in chipdb.wires_of_tile(tile) {
                    let root = chipdb.canonical_wire(wire);
                    roots.root_of_wire.push(number(root));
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
        let mut node_of_root = vec![NodeId(u32::MAX); wire_numbers.len()];
        for (index, &wire) in wires.iter().enumerate() {
            node_of_root[number(wire) as usize] = NodeId::at(index);
        }
        let node_of_wire: Box<[NodeId]> = roots
            .iter()
            .flat_map(|part| &part.root_of_wire)
            .map(|&root| node_of_root[root as usize])
            .collect();
        drop((node_of_root, roots));

        let counts = on_every_core(parts_of(connected), |nodes| {
            let (mut downhill, mut uphill) = (Cursor::default(), Cursor::default());
            let mut classes = FxHashSet::default();
            let count = nodes.len();
            for &wire in &wires[nodes] {
                downhill.open_node();
                uphill.open_node();
                chipdb.node_members_cb(wire, |member| {
                    let info = chipdb.wire_info(member);
                    let (tile, down) = (member.tile(), info.pips_downhill.get());
                    downhill.pass(tile, down.len());
                    uphill.pass(tile, info.pips_uphill.len());
                    let class = |&index: &i32| chipdb.timing_class(PipId::new(tile, index));
                    classes.extend(down.iter().map(class));
                });
            }
            ((count, downhill.extent), (count, uphill.extent), classes)
        });
        let mut timing_classes: Vec<TimingClass> = counts
            .iter()
            .flat_map(|(_, _, classes)| classes)
            .copied()
            .collect();
        timing_classes.sort_unstable();
        timing_classes.dedup();
        let class_numbers: FxHashMap<TimingClass, ArcClass> = (0..)
            .map(ArcClass::at)
            .zip(&timing_classes)
            .map(|(number, &class)| (class, number))
            .collect();
        let (down_parts, up_parts): (Vec<_>, Vec<_>) =
            counts.iter().map(|&(down, up, _)| (down, up)).unzip();
        let mut downhill = Arcs::with_room(wires.len(), &down_parts);
        let mut uphill = Arcs::with_room(wires.len(), &up_parts);
        assert_eq!(
            downhill.arcs.len(),
            uphill.arcs.len(),
            "every pip leaves one node and enters one node"
        );

        let node = |wire| node_of_wire[number(wire) as usize];
        let arc = |tile, index: i32, far: fn(&ChipDb, PipId) -> WireId| {
            let pip = PipId::new(tile, index);
            TileArc {
                node: node(far(chipdb, pip)),
                pip: u16::try_from(index).expect("a pip index fits u16"),
                class: class_numbers[&chipdb.timing_class(pip)],
            }
        };
        let rooms = downhill.split(&down_parts).zip(uphill.split(&up_parts));
        on_every_core(
            parts_of(connected).zip(rooms),
            |(nodes, (mut downhill, mut uphill))| {
                for &wire in &wires[nodes] {
                    downhill.open_node();
                    uphill.open_node();
                    chipdb.node_members_cb(wire, |member| {
                        let info = chipdb.wire_info(member);
                        let tile = member.tile();
                        let (x, y) = chipdb.tile_xy(tile);
                        let xy = (
                            i16::try_from(x).expect("a tile x fits i16"),
                            i16::try_from(y).expect("a tile y fits i16"),
                        );
                        let down = info.pips_downhill.get().iter();
                        downhill.write(
                            tile,
                            xy,
                            down.map(|&i| arc(tile, i, ChipDb::pip_dst_tile_wire)),
                        );
                        let up = info.pips_uphill.get().iter();
                        uphill.write(
                            tile,
                            xy,
                            up.map(|&i| arc(tile, i, ChipDb::pip_src_tile_wire)),
                        );
                    });
                }
            },
        );
        Self {
            width: chipdb.width(),
            wire_numbers,
            node_of_wire,
            wires,
            timing_classes: timing_classes.into_boxed_slice(),
            downhill,
            uphill,
        }
    }

    /// The number of nodes; ids run `0..nodes()`.
    #[inline]
    pub fn nodes(&self) -> usize {
        self.wires.len()
    }

    /// Every timing class an arc has, for tables indexed by [`ArcClass`].
    pub fn timing_classes(&self) -> &[TimingClass] {
        &self.timing_classes
    }

    /// The node any tile wire belongs to. Panics when the chipdb has no such wire.
    #[inline]
    pub fn node(&self, wire: WireId) -> NodeId {
        self.node_of_wire[self.wire_numbers.number(wire) as usize]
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
        let by_id: Vec<WireId> = graph.wires.to_vec();
        assert_eq!(by_id, [connected, isolated].concat());
    }
}
