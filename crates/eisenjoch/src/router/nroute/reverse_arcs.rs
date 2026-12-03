//! The uphill arcs of every routing node as one CSR, so a reverse cost-to-go
//! relaxation reads each arc's source node and congestion-free cost directly.
//! Arcs are grouped by the tile their pip sits in, so the box test runs once
//! per group. The build counts each chipdb tile's groups and arcs, then fills
//! each tile's ranges in parallel, so the output is the same for any pool size.

use rayon::prelude::*;

use crate::chipdb::{ChipDb, FlatPips, FlatWire, PipId, TileTypePod, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::router::search::astar::pip_cost;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct PipTile {
    x: i16,
    y: i16,
    arcs_start: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ReverseArc {
    source: FlatWire,
    cost: DelayT,
}

/// Every pip driving a canonical node, without `check_pip_avail`, at
/// [`default_pip_cost`](crate::router::search::astar::default_pip_cost).
#[derive(PartialEq, Eq)]
pub struct ReverseArcs {
    node_tiles: Box<[u32]>,
    tiles: Box<[PipTile]>,
    arcs: Box<[ReverseArc]>,
    max_cost: DelayT,
}

fn offset(len: usize) -> u32 {
    u32::try_from(len).expect("a chipdb has fewer than 2^32 pips")
}

fn tile_xy(chipdb: &ChipDb, tile: i32) -> (i16, i16) {
    let (x, y) = chipdb.tile_xy(tile);
    (
        i16::try_from(x).expect("a tile x fits i16"),
        i16::try_from(y).expect("a tile y fits i16"),
    )
}

fn tile_wire(tile: i32, index: usize) -> WireId {
    WireId::new(tile, i32::try_from(index).expect("a wire index fits i32"))
}

fn wire_index(index: i32) -> usize {
    usize::try_from(index).expect("a wire index is non-negative")
}

/// The flat canonical node of every flat tile wire, sliced per chipdb tile.
struct WireNodes {
    tile_starts: Box<[usize]>,
    nodes: Box<[FlatWire]>,
}

impl WireNodes {
    fn new(chipdb: &ChipDb) -> Self {
        let flat_wires = chipdb.flat_wires();
        let tiles = 0..chipdb.num_tiles();
        let wire_count = |tile| chipdb.tile_type(tile).wires.get().len();
        let mut tile_starts = Vec::with_capacity(tiles.len() + 1);
        let mut start = 0;
        for tile in tiles.clone() {
            tile_starts.push(start);
            let count = wire_count(tile);
            if count > 0 {
                assert_eq!(
                    flat_wires.flat(tile_wire(tile, 0)).index(),
                    start,
                    "tile wires come in flat order"
                );
            }
            start += count;
        }
        tile_starts.push(start);
        assert_eq!(start, flat_wires.len(), "one entry per tile wire");
        let nodes: Vec<FlatWire> = tiles
            .into_par_iter()
            .flat_map_iter(|tile| {
                (0..wire_count(tile)).map(move |index| {
                    flat_wires.flat(chipdb.canonical_wire(tile_wire(tile, index)))
                })
            })
            .collect();
        Self {
            tile_starts: tile_starts.into_boxed_slice(),
            nodes: nodes.into_boxed_slice(),
        }
    }

    fn start(&self, tile: i32) -> usize {
        self.tile_starts[usize::try_from(tile).expect("a tile is non-negative")]
    }

    fn tile(&self, tile: i32) -> &[FlatWire] {
        let tile = usize::try_from(tile).expect("a tile is non-negative");
        &self.nodes[self.tile_starts[tile]..self.tile_starts[tile + 1]]
    }
}

trait TileSink {
    fn wire(&mut self);
    fn group(&mut self, xy: (i16, i16));
    fn member(&mut self, member: WireId, tile_type: &TileTypePod, uphill: &[i32]);
}

fn walk_tile(chipdb: &ChipDb, wire_nodes: &WireNodes, tile: i32, sink: &mut impl TileSink) {
    let start = wire_nodes.start(tile);
    let own_type = chipdb.tile_type(tile);
    for (index, node) in wire_nodes.tile(tile).iter().enumerate() {
        sink.wire();
        if node.index() != start + index {
            continue;
        }
        let mut group = None;
        chipdb.node_members_cb(tile_wire(tile, index), |member| {
            let tile_type = if member.tile() == tile {
                own_type
            } else {
                chipdb.tile_type(member.tile())
            };
            let uphill = tile_type.wires.get()[wire_index(member.index())]
                .pips_uphill
                .get();
            if uphill.is_empty() {
                return;
            }
            let xy = tile_xy(chipdb, member.tile());
            if group != Some(xy) {
                sink.group(xy);
                group = Some(xy);
            }
            sink.member(member, tile_type, uphill);
        });
    }
}

#[derive(Clone, Copy, Default)]
struct Extent {
    groups: usize,
    arcs: usize,
}

impl Extent {
    fn plus(self, other: Self) -> Self {
        Self {
            groups: self.groups + other.groups,
            arcs: self.arcs + other.arcs,
        }
    }
}

impl TileSink for Extent {
    fn wire(&mut self) {}

    fn group(&mut self, _: (i16, i16)) {
        self.groups += 1;
    }

    fn member(&mut self, _: WireId, _: &TileTypePod, uphill: &[i32]) {
        self.arcs += uphill.len();
    }
}

struct TileFill<'a> {
    chipdb: &'a ChipDb,
    wire_nodes: &'a WireNodes,
    flat_pips: &'a FlatPips,
    delays: &'a [DelayT],
    tile: i32,
    start: Extent,
    node_tiles: &'a mut [u32],
    tiles: &'a mut [PipTile],
    arcs: &'a mut [ReverseArc],
    wires: usize,
    filled: Extent,
    max_cost: DelayT,
}

impl TileFill<'_> {
    fn run(mut self) -> DelayT {
        walk_tile(self.chipdb, self.wire_nodes, self.tile, &mut self);
        assert_eq!(
            self.wires,
            self.node_tiles.len(),
            "every wire of the tile is filled"
        );
        assert_eq!(
            self.filled.groups,
            self.tiles.len(),
            "every counted group is filled"
        );
        assert_eq!(
            self.filled.arcs,
            self.arcs.len(),
            "every counted arc is filled"
        );
        self.max_cost
    }
}

impl TileSink for TileFill<'_> {
    fn wire(&mut self) {
        self.node_tiles[self.wires] = offset(self.start.groups + self.filled.groups);
        self.wires += 1;
    }

    fn group(&mut self, (x, y): (i16, i16)) {
        self.tiles[self.filled.groups] = PipTile {
            x,
            y,
            arcs_start: offset(self.start.arcs + self.filled.arcs),
        };
        self.filled.groups += 1;
    }

    fn member(&mut self, member: WireId, tile_type: &TileTypePod, uphill: &[i32]) {
        let pips = tile_type.pips.get();
        let sources = self.wire_nodes.tile(member.tile());
        let first_pip = self.flat_pips.flat(PipId::new(member.tile(), 0)).index();
        for &pip in uphill {
            let index = usize::try_from(pip).expect("a pip index is non-negative");
            let cost = pip_cost(self.delays[first_pip + index]);
            assert!(
                cost >= 1,
                "{:?} costs {cost}, at least 1",
                PipId::new(member.tile(), pip)
            );
            self.max_cost = self.max_cost.max(cost);
            self.arcs[self.filled.arcs] = ReverseArc {
                source: sources[wire_index(pips[index].src_wire)],
                cost,
            };
            self.filled.arcs += 1;
        }
    }
}

impl ReverseArcs {
    /// Panics when a pip costs less than 1 or a tile coordinate leaves `i16`.
    pub fn new(ctx: &Context) -> Self {
        let chipdb = ctx.chipdb();
        let wires = chipdb.flat_wires().len();
        let wire_nodes = WireNodes::new(chipdb);
        let tiles = 0..chipdb.num_tiles();
        let extents: Vec<Extent> = tiles
            .clone()
            .into_par_iter()
            .map(|tile| {
                let mut extent = Extent::default();
                walk_tile(chipdb, &wire_nodes, tile, &mut extent);
                extent
            })
            .collect();
        let total = extents
            .iter()
            .fold(Extent::default(), |sum, &extent| sum.plus(extent));

        let mut node_tiles = vec![0; wires + 1];
        let mut pip_tiles = vec![PipTile::default(); total.groups + 1];
        let mut arcs = vec![
            ReverseArc {
                source: FlatWire::from_raw(0),
                cost: 0,
            };
            total.arcs
        ];
        let mut node_rest = &mut node_tiles[..wires];
        let mut tile_rest = &mut pip_tiles[..total.groups];
        let mut arc_rest = &mut arcs[..];
        let mut start = Extent::default();
        let mut fills = Vec::with_capacity(extents.len());
        for (tile, &extent) in tiles.zip(&extents) {
            let wire_count = wire_nodes.tile(tile).len();
            fills.push(TileFill {
                chipdb,
                wire_nodes: &wire_nodes,
                flat_pips: chipdb.flat_pips(),
                delays: ctx.pip_max_delays(),
                tile,
                start,
                node_tiles: node_rest
                    .split_off_mut(..wire_count)
                    .expect("tile wires come in flat order"),
                tiles: tile_rest
                    .split_off_mut(..extent.groups)
                    .expect("counted groups"),
                arcs: arc_rest.split_off_mut(..extent.arcs).expect("counted arcs"),
                wires: 0,
                filled: Extent::default(),
                max_cost: 0,
            });
            start = start.plus(extent);
        }
        assert!(node_rest.is_empty(), "one entry per tile wire");
        let max_cost = fills.into_par_iter().map(TileFill::run).max().unwrap_or(0);

        node_tiles[wires] = offset(total.groups);
        pip_tiles[total.groups] = PipTile {
            x: 0,
            y: 0,
            arcs_start: offset(total.arcs),
        };
        Self {
            node_tiles: node_tiles.into_boxed_slice(),
            tiles: pip_tiles.into_boxed_slice(),
            arcs: arcs.into_boxed_slice(),
            max_cost,
        }
    }

    /// The largest arc cost.
    pub fn max_cost(&self) -> DelayT {
        self.max_cost
    }

    /// Call `relax` with the source and cost of every arc into `node` whose
    /// pip lies in `bbox`.
    #[inline]
    pub fn for_each_uphill(
        &self,
        node: FlatWire,
        bbox: &BoundingBox,
        mut relax: impl FnMut(FlatWire, DelayT),
    ) {
        let node = node.index();
        let groups = self.node_tiles[node] as usize..self.node_tiles[node + 1] as usize;
        for group in groups {
            let tile = self.tiles[group];
            if !bbox.contains(i32::from(tile.x), i32::from(tile.y)) {
                continue;
            }
            let arcs = tile.arcs_start as usize..self.tiles[group + 1].arcs_start as usize;
            for arc in &self.arcs[arcs] {
                relax(arc.source, arc.cost);
            }
        }
    }
}
