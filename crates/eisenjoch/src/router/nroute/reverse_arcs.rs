//! The uphill arcs of every routing node as one CSR, so a reverse cost-to-go
//! relaxation reads each arc's source node and congestion-free cost directly
//! instead of walking node members, canonicalising sources and looking up pip
//! delays. Arcs are grouped by the tile their pip sits in, so the box test
//! runs once per group.

use crate::chipdb::{FlatWire, PipId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::router::search::astar::default_pip_cost;

#[derive(Clone, Copy)]
struct PipTile {
    x: i16,
    y: i16,
    arcs_start: u32,
}

#[derive(Clone, Copy)]
struct ReverseArc {
    source: FlatWire,
    cost: DelayT,
}

/// Every pip driving a canonical node, without `check_pip_avail`, at
/// [`default_pip_cost`].
pub struct ReverseArcs {
    node_tiles: Box<[u32]>,
    tiles: Box<[PipTile]>,
    arcs: Box<[ReverseArc]>,
    max_cost: DelayT,
}

fn offset(len: usize) -> u32 {
    u32::try_from(len).expect("a chipdb has fewer than 2^32 pips")
}

impl ReverseArcs {
    /// Panics when a pip costs less than 1 or a tile coordinate leaves `i16`.
    pub fn new(ctx: &Context) -> Self {
        let chipdb = ctx.chipdb();
        let flat_wires = chipdb.flat_wires();
        let mut node_tiles = Vec::with_capacity(flat_wires.len() + 1);
        let mut tiles: Vec<PipTile> = Vec::new();
        let mut arcs = Vec::new();
        let mut max_cost = 0;
        for wire in chipdb.tile_wires() {
            assert_eq!(
                flat_wires.flat(wire).index(),
                node_tiles.len(),
                "tile wires come in flat order"
            );
            node_tiles.push(offset(tiles.len()));
            if chipdb.canonical_wire(wire) != wire {
                continue;
            }
            let first_tile = tiles.len();
            chipdb.pips_uphill_cb(wire, |pip: PipId| {
                let (x, y) = chipdb.tile_xy(pip.tile());
                let (x, y) = (
                    i16::try_from(x).expect("a tile x fits i16"),
                    i16::try_from(y).expect("a tile y fits i16"),
                );
                if tiles[first_tile..]
                    .last()
                    .is_none_or(|tile| (tile.x, tile.y) != (x, y))
                {
                    tiles.push(PipTile {
                        x,
                        y,
                        arcs_start: offset(arcs.len()),
                    });
                }
                let cost = default_pip_cost(ctx, pip);
                assert!(cost >= 1, "{pip:?} costs {cost}, at least 1");
                max_cost = max_cost.max(cost);
                arcs.push(ReverseArc {
                    source: flat_wires.flat(chipdb.pip_src_wire(pip)),
                    cost,
                });
            });
        }
        assert_eq!(
            node_tiles.len(),
            flat_wires.len(),
            "one entry per tile wire"
        );
        node_tiles.push(offset(tiles.len()));
        tiles.push(PipTile {
            x: 0,
            y: 0,
            arcs_start: offset(arcs.len()),
        });
        Self {
            node_tiles: node_tiles.into_boxed_slice(),
            tiles: tiles.into_boxed_slice(),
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
