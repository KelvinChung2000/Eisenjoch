//! The routing graph: nodes joined by pips. Arcs are grouped by the tile wire
//! their pips join, so a region test runs once per group. An arc stores only the
//! node at its far end. Its pip and timing class repeat from tile to tile, so
//! groups that agree on them share one run of [`PipClass`].

use std::collections::BTreeMap;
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

/// The pip of an arc, as an index into its tile's pips, and the arc's class.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PipClass {
    pip: u16,
    class: ArcClass,
}

/// What fixes the pips and classes of the arcs that enter a node at one tile wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct EntryWire {
    tile_type: i32,
    wire: i32,
    node_timing: i32,
}

/// The number of every timing class in use, by pip index and then node index.
struct ClassNumbers {
    nodes: usize,
    numbers: Vec<Option<ArcClass>>,
}

impl ClassNumbers {
    /// Numbers `classes`, which are sorted, in their order.
    fn new(classes: &[TimingClass]) -> Self {
        let past = |index: fn(&TimingClass) -> i32| {
            let last = classes.iter().map(index).max();
            last.map_or(0, |last| Self::slot(last) + 1)
        };
        let (pips, nodes) = (past(|class| class.pip), past(|class| class.node));
        let mut numbers = vec![None; pips * nodes];
        for (index, class) in classes.iter().enumerate() {
            numbers[Self::slot(class.pip) * nodes + Self::slot(class.node)] =
                Some(ArcClass::at(index));
        }
        Self { nodes, numbers }
    }

    /// Slot 0 is for no timing, index -1.
    fn slot(timing: i32) -> usize {
        usize::try_from(timing + 1).expect("a timing index is at least -1")
    }

    fn get(&self, class: TimingClass) -> ArcClass {
        self.numbers[Self::slot(class.pip) * self.nodes + Self::slot(class.node)]
            .expect("every pip enters a node at a wire already numbered")
    }
}

/// Distinct runs of [`PipClass`], one after the other in the order they first come.
#[derive(Default)]
struct Bundles {
    starts: FxHashMap<Box<[PipClass]>, u32>,
    pips: Vec<PipClass>,
}

impl Bundles {
    /// Where `bundle` starts in `pips`, adding it if it is new.
    fn start_of(&mut self, bundle: &[PipClass]) -> u32 {
        if let Some(&start) = self.starts.get(bundle) {
            return start;
        }
        let start = offset(self.pips.len());
        self.pips.extend(bundle);
        self.starts.insert(bundle.into(), start);
        start
    }

    /// Add every bundle of `other`; returns where each start of `other` went.
    fn absorb(&mut self, other: &Self) -> FxHashMap<u32, u32> {
        let mut bundles: Vec<_> = other.starts.iter().collect();
        bundles.sort_unstable_by_key(|&(_, &start)| start);
        bundles
            .into_iter()
            .map(|(bundle, &start)| (start, self.start_of(bundle)))
            .collect()
    }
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
    fn add(&mut self, arcs: usize) {
        self.tiles += usize::from(arcs > 0);
        self.arcs += arcs;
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
    fn open_node(&mut self) {
        let first_tile = self.first_tiles.next().expect("the part has this node");
        *first_tile = offset(self.start.tiles + self.written.tiles);
    }

    /// Write the arcs of the node opened last that join it at one wire of the
    /// tile at `(x, y)`: their far nodes, and where their pips start.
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
    pips: Box<[PipClass]>,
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

        let entry = |member: WireId, node_timing| EntryWire {
            tile_type: chipdb.tile_type_index(member.tile()),
            wire: member.index(),
            node_timing,
        };
        let counts = on_every_core(parts_of(connected), |nodes| {
            let (mut downhill, mut uphill) = (Extent::default(), Extent::default());
            let mut entries: FxHashMap<EntryWire, WireId> = FxHashMap::default();
            let count = nodes.len();
            let mut timings = Vec::with_capacity(count);
            for &wire in &wires[nodes] {
                let timing = chipdb.wire_timing_index(wire);
                timings.push(timing);
                chipdb.node_members_cb(wire, |member| {
                    let info = chipdb.wire_info(member);
                    downhill.add(info.pips_downhill.len());
                    uphill.add(info.pips_uphill.len());
                    if !info.pips_uphill.is_empty() {
                        entries.entry(entry(member, timing)).or_insert(member);
                    }
                });
            }
            ((count, downhill), (count, uphill), timings, entries)
        });
        let node_timings: Vec<i32> = counts
            .iter()
            .flat_map(|(_, _, timings, _)| timings)
            .copied()
            .collect();
        let entries: BTreeMap<EntryWire, WireId> = counts
            .iter()
            .flat_map(|(.., entries)| entries)
            .map(|(&entry, &member)| (entry, member))
            .collect();
        let entering = |(entry, member): (&EntryWire, &WireId)| {
            let (tile, node) = (member.tile(), entry.node_timing);
            let pips = chipdb.wire_info(*member).pips_uphill.get().iter();
            pips.map(move |&index| {
                let pip = chipdb.pip_timing_index(PipId::new(tile, index));
                (index, TimingClass { pip, node })
            })
        };
        let classes = entries.iter().flat_map(entering).map(|(_, class)| class);
        let mut timing_classes: Vec<TimingClass> =
            classes.collect::<FxHashSet<_>>().into_iter().collect();
        timing_classes.sort_unstable();
        let class_numbers = ClassNumbers::new(&timing_classes);
        let pip_class = |index: i32, class| PipClass {
            pip: u16::try_from(index).expect("a pip index fits u16"),
            class: class_numbers.get(class),
        };
        let mut bundles = Bundles::default();
        let entry_pips: FxHashMap<EntryWire, u32> = entries
            .iter()
            .map(|(entry, member)| {
                let pips = entering((entry, member)).map(|(index, class)| pip_class(index, class));
                (*entry, bundles.start_of(&pips.collect::<Vec<_>>()))
            })
            .collect();

        let (down_parts, up_parts): (Vec<_>, Vec<_>) =
            counts.iter().map(|&(down, up, ..)| (down, up)).unzip();
        drop(counts);
        let mut downhill = Arcs::with_room(wires.len(), &down_parts);
        let mut uphill = Arcs::with_room(wires.len(), &up_parts);
        assert_eq!(
            downhill.nodes.len(),
            uphill.nodes.len(),
            "every pip leaves one node and enters one node"
        );
        let node = |wire| node_of_wire[number(wire) as usize];
        let rooms = downhill.split(&down_parts).zip(uphill.split(&up_parts));
        let parts = on_every_core(
            parts_of(connected).zip(rooms),
            |(nodes, (mut downhill, mut uphill))| {
                let mut leaving = Bundles::default();
                let (mut far, mut bundle) = (Vec::new(), Vec::new());
                for (&wire, &timing) in wires[nodes.clone()].iter().zip(&node_timings[nodes]) {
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
                        let pip = |&index: &i32| PipId::new(tile, index);
                        let up = info.pips_uphill.get();
                        if !up.is_empty() {
                            far.clear();
                            far.extend(
                                up.iter()
                                    .map(|index| node(chipdb.pip_src_tile_wire(pip(index)))),
                            );
                            uphill.write(xy, &far, entry_pips[&entry(member, timing)]);
                        }
                        let down = info.pips_downhill.get();
                        if !down.is_empty() {
                            far.clear();
                            bundle.clear();
                            for pip in down.iter().map(pip) {
                                let node = node(chipdb.pip_dst_tile_wire(pip));
                                let class = TimingClass {
                                    pip: chipdb.pip_timing_index(pip),
                                    node: node_timings[node.index()],
                                };
                                far.push(node);
                                bundle.push(pip_class(pip.index(), class));
                            }
                            downhill.write(xy, &far, leaving.start_of(&bundle));
                        }
                    });
                }
                (leaving, downhill.tiles)
            },
        );
        let moves: Vec<FxHashMap<u32, u32>> = parts
            .iter()
            .map(|(leaving, _)| bundles.absorb(leaving))
            .collect();
        on_every_core(parts.into_iter().zip(&moves), |((_, tiles), moves)| {
            for tile in tiles {
                tile.first_pip = moves[&tile.first_pip];
            }
        });
        Self {
            width: chipdb.width(),
            wire_numbers,
            node_of_wire,
            wires,
            timing_classes: timing_classes.into_boxed_slice(),
            pips: bundles.pips.into_boxed_slice(),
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
