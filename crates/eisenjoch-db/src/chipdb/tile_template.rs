//! Per-tile-type intra-tile PIP graph (CSR) and boundary-wire classification by side and span
//! bucket, shared by the opt_trans switch-matrix cache and the router lookahead.

use rustc_hash::FxHashMap;

use crate::chipdb::ChipDb;
use crate::read_packed;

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
        if dx.abs() >= dy.abs() {
            if dx > 0 {
                Some(Self::East)
            } else {
                Some(Self::West)
            }
        } else if dy > 0 {
            Some(Self::South)
        } else {
            Some(Self::North)
        }
    }
}

/// Spans 0-1 / 2-3 / 4-6 / 7-12 / >12: xc7's single / double / quad-hex / longline / chip-wide tiers.
#[inline]
pub fn span_bucket_of(span: i32) -> u8 {
    match span {
        0 => 0,
        1 => 0,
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

#[derive(Clone, Debug, Default)]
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
        let tt = chipdb.tile_type_by_index(tt_idx);
        let n_wires = tt.wires.len();
        let pips = tt.pips.get();
        let n_pips = pips.len();

        let mut out_deg = vec![0u32; n_wires];
        for pip in pips {
            let src: i32 = unsafe { read_packed!(*pip, src_wire) };
            let s = src as usize;
            if s < n_wires {
                out_deg[s] += 1;
            }
        }
        let mut pip_offsets = Vec::with_capacity(n_wires + 1);
        pip_offsets.push(0u32);
        let mut running = 0u32;
        for &d in &out_deg {
            running += d;
            pip_offsets.push(running);
        }
        let mut cursors = pip_offsets.clone();
        let mut pip_dst = vec![0u32; running as usize];
        for pip in pips {
            let src: i32 = unsafe { read_packed!(*pip, src_wire) };
            let dst: i32 = unsafe { read_packed!(*pip, dst_wire) };
            let s = src as usize;
            if s < n_wires {
                let slot = cursors[s] as usize;
                cursors[s] = slot as u32 + 1;
                pip_dst[slot] = dst.max(0) as u32;
            }
        }

        // A wire whose node shape leaves the tile is a boundary wire: the dominant-axis delta
        // sets its side, the max `|dx|+|dy|` its span bucket.
        let mut boundary_wires_by_port: FxHashMap<u16, Vec<u32>> = FxHashMap::default();
        let mut boundary_all = Vec::new();
        for wire_idx in 0..n_wires {
            let Some(shape) = chipdb.wire_node_shape(representative_tile, wire_idx) else {
                continue;
            };
            let mut is_boundary = false;
            let mut best_side: Option<Side> = None;
            let mut best_span = 0i32;
            for tw in shape.tile_wires.get() {
                let dx: i16 = unsafe { read_packed!(*tw, dx) };
                let dy: i16 = unsafe { read_packed!(*tw, dy) };
                let dx = i32::from(dx);
                let dy = i32::from(dy);
                let span = dx.abs() + dy.abs();
                if span == 0 {
                    continue;
                }
                is_boundary = true;
                if span > best_span {
                    if let Some(s) = Side::from_delta(dx, dy) {
                        best_side = Some(s);
                        best_span = span;
                    }
                }
            }
            if is_boundary {
                boundary_all.push(wire_idx as u32);
                if let Some(side) = best_side {
                    let key = port_key(side, span_bucket_of(best_span));
                    boundary_wires_by_port
                        .entry(key)
                        .or_default()
                        .push(wire_idx as u32);
                }
            }
        }

        Self {
            n_wires,
            n_pips,
            pip_offsets,
            pip_dst,
            pip_base_cost: PIP_BASE_COST_INT,
            boundary_wires_by_port,
            boundary_wires_all: boundary_all,
        }
    }
}

/// Pooled per thread at the call site to avoid per-miss allocation.
#[derive(Debug)]
pub struct TileLocalWs {
    /// Shortest-path distance per wire (`u32::MAX` = unreached).
    pub dist: Vec<u32>,
    /// Bucket heap: outer `Vec` indexed by integer distance, inner `Vec` is
    /// the list of wires at that distance.
    pub buckets: Vec<Vec<u32>>,
}

impl TileLocalWs {
    pub fn new() -> Self {
        Self {
            dist: Vec::new(),
            buckets: Vec::new(),
        }
    }

    pub fn reset(&mut self, n_wires: usize) {
        self.dist.clear();
        self.dist.resize(n_wires, u32::MAX);
        for b in &mut self.buckets {
            b.clear();
        }
    }
}

impl Default for TileLocalWs {
    fn default() -> Self {
        Self::new()
    }
}
