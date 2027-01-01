//! Per-tile-type intra-tile PIP graph (CSR) and boundary-wire classification by side and span
//! bucket, shared by the opt_trans switch-matrix cache and the router lookahead.

use rustc_hash::FxHashMap;

use super::ChipDb;
use himbaechel_chipdb::chipdb::{NodeShapePod, RawRecords};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Side {
    North = 0,
    East = 1,
    South = 2,
    West = 3,
}

impl Side {
    /// Dominant axis: larger `|dx|` wins; ties go east/west.
    pub fn from_delta(dx: i32, dy: i32) -> Option<Self> {
        if dx == 0 && dy == 0 {
            return None;
        }
        Some(if dx.abs() >= dy.abs() {
            if dx > 0 {
                Self::East
            } else {
                Self::West
            }
        } else if dy > 0 {
            Self::South
        } else {
            Self::North
        })
    }
}

/// Spans 0-1 / 2-3 / 4-6 / 7-12 / >12: xc7's single / double / quad-hex / longline / chip-wide tiers.
#[inline]
pub fn span_bucket_of(span: i32) -> u8 {
    match span {
        0 | 1 => 0,
        2 | 3 => 1,
        4..=6 => 2,
        7..=12 => 3,
        _ => 4,
    }
}

#[inline]
pub fn port_key(side: Side, span_bucket: u8) -> u16 {
    ((side as u16) << 8) | u16::from(span_bucket)
}

/// Per-PIP hop cost in `DIST_SCALE` integer units: about 0.1 × one tile of wire.
pub const PIP_BASE_COST_INT: u32 = 10;

#[derive(Clone, Debug)]
pub struct TileTypeTemplate {
    pub n_wires: usize,
    pub n_pips: usize,
    /// CSR offsets: for wire `w`, its outgoing PIPs are
    /// `pip_dst[pip_offsets[w]..pip_offsets[w+1]]`.
    pub pip_offsets: Vec<u32>,
    pub pip_dst: Vec<u32>,
    /// Per-PIP hop cost in `DIST_SCALE` integer units, uniform across PIPs.
    pub pip_base_cost: u32,
    /// Boundary wires grouped by `port_key(side, span_bucket)`.
    pub boundary_wires_by_port: FxHashMap<u16, Vec<u32>>,
    /// All boundary wires (any side) — used as the super-source for
    /// entry-side-averaged tile-local Dijkstra.
    pub boundary_wires_all: Vec<u32>,
}

impl TileTypeTemplate {
    pub fn empty() -> Self {
        Self {
            n_wires: 0,
            n_pips: 0,
            pip_offsets: vec![0],
            pip_dst: Vec::new(),
            pip_base_cost: PIP_BASE_COST_INT,
            boundary_wires_by_port: FxHashMap::default(),
            boundary_wires_all: Vec::new(),
        }
    }

    /// Build from chipdb for a single tile type. `representative_tile` is any
    /// tile instance of that type; used to resolve wire node shapes.
    pub fn from_chipdb(chipdb: &ChipDb, tt_idx: i32, representative_tile: i32) -> Self {
        let tile_type = chipdb.tile_type_by_index(tt_idx);
        let n_wires = tile_type.wires.len();
        let pips = tile_type.pips.get();

        let mut pip_offsets = vec![0u32; n_wires + 1];
        for pip in pips {
            pip_offsets[pip.src_wire as usize + 1] += 1;
        }
        for wire in 0..n_wires {
            pip_offsets[wire + 1] += pip_offsets[wire];
        }
        let mut next_slot = pip_offsets.clone();
        let mut pip_dst = vec![0u32; pips.len()];
        for pip in pips {
            let slot = &mut next_slot[pip.src_wire as usize];
            pip_dst[*slot as usize] = pip.dst_wire as u32;
            *slot += 1;
        }

        let mut boundary_wires_by_port: FxHashMap<u16, Vec<u32>> = FxHashMap::default();
        let mut boundary_wires_all = Vec::new();
        for wire in 0..n_wires {
            let shape = chipdb.wire_node_shape(representative_tile, wire);
            if let Some(port) = shape.and_then(boundary_port) {
                let wire = wire as u32;
                boundary_wires_all.push(wire);
                boundary_wires_by_port.entry(port).or_default().push(wire);
            }
        }

        Self {
            n_wires,
            n_pips: pips.len(),
            pip_offsets,
            pip_dst,
            pip_base_cost: PIP_BASE_COST_INT,
            boundary_wires_by_port,
            boundary_wires_all,
        }
    }
}

/// The [`port_key`] of a node that leaves its tile: the side and the span of its farthest wire,
/// the first of several. `None` when the node stays in the tile.
fn boundary_port(shape: &NodeShapePod) -> Option<u16> {
    let (mut farthest, mut port) = (0, None);
    for wire in shape.tile_wires.get() {
        let (dx, dy) = (i32::from(wire.dx), i32::from(wire.dy));
        let span = dx.abs() + dy.abs();
        if span > farthest {
            farthest = span;
            port = Side::from_delta(dx, dy).map(|side| port_key(side, span_bucket_of(span)));
        }
    }
    port
}

/// Pooled per thread at the call site to avoid per-miss allocation.
#[derive(Debug, Default)]
pub struct TileLocalWs {
    /// Shortest-path distance per wire (`u32::MAX` = unreached).
    pub dist: Vec<u32>,
    /// Bucket heap: outer `Vec` indexed by integer distance, inner `Vec` is
    /// the list of wires at that distance.
    pub buckets: Vec<Vec<u32>>,
}

impl TileLocalWs {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self, n_wires: usize) {
        self.dist.clear();
        self.dist.resize(n_wires, u32::MAX);
        for b in &mut self.buckets {
            b.clear();
        }
    }
}
