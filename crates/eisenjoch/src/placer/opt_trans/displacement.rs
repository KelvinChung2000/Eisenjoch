//! Shift-invariant displacement table: one Dijkstra from a central node gives
//! distances by relative offset `(dx, dy)`, valid where the pipe graph is
//! near-uniform. Drives the `DisplacementPure / Sparse / Warmstart` variants.

use crate::placer::opt_trans::network::{PipeNetwork, DIST_SCALE};
use crate::placer::opt_trans::path_solver;
use rustc_hash::FxHashMap;

/// Half-width of the displacement table in tiles; covers most net bounding boxes.
pub(crate) const DISP_RADIUS: i32 = 20;

pub(crate) struct DisplacementTable {
    pub radius: i32,
    pub stride: i32,
    /// `dist[(dy + R) * stride + (dx + R)]`, in `pipe_costs_int` units;
    /// `u32::MAX` means unreachable within the radius.
    pub dist: Vec<u32>,
    /// Most common tile type; pairs on it count as uniform.
    pub uniform_tile_type: u16,
}

impl DisplacementTable {
    pub(crate) fn build(network: &PipeNetwork) -> Option<Self> {
        let uniform_tile_type = dominant_tile_type(network)?;
        let center_node = find_center_uniform_node(network, uniform_tile_type)?;

        let n_nodes = network.nodes.len();
        let mut dist_nodes = vec![f64::INFINITY; n_nodes];
        // Live pipe costs: near-quiescent networks make the bias from a hot
        // pipe near the center negligible.
        path_solver::dijkstra_single_source(
            network,
            center_node,
            |pipe| pipe.base_resistance,
            &mut dist_nodes,
        );

        let stride = 2 * DISP_RADIUS + 1;
        let tbl_size = (stride * stride) as usize;
        let mut dist = vec![u32::MAX; tbl_size];

        let center_x = network.nodes[center_node].tile_x;
        let center_y = network.nodes[center_node].tile_y;

        for (node_idx, &d) in dist_nodes.iter().enumerate() {
            if !d.is_finite() {
                continue;
            }
            let node = &network.nodes[node_idx];
            let dx = node.tile_x - center_x;
            let dy = node.tile_y - center_y;
            if dx.abs() > DISP_RADIUS || dy.abs() > DISP_RADIUS {
                continue;
            }
            let idx = ((dy + DISP_RADIUS) * stride + (dx + DISP_RADIUS)) as usize;
            let q = (d * DIST_SCALE).round();
            let q32 = if q >= f64::from(u32::MAX) {
                u32::MAX - 1
            } else {
                (q as u32).max(1)
            };
            if q32 < dist[idx] {
                dist[idx] = q32;
            }
        }
        let self_idx = (DISP_RADIUS * stride + DISP_RADIUS) as usize;
        dist[self_idx] = 0;

        Some(Self {
            radius: DISP_RADIUS,
            stride,
            dist,
            uniform_tile_type,
        })
    }

    #[inline]
    pub(crate) fn lookup(&self, dx: i32, dy: i32) -> Option<u32> {
        if dx.abs() > self.radius || dy.abs() > self.radius {
            return None;
        }
        let idx = ((dy + self.radius) * self.stride + (dx + self.radius)) as usize;
        let d = self.dist[idx];
        if d == u32::MAX {
            None
        } else {
            Some(d)
        }
    }

    /// Returns `true` iff the source + every non-zero-demand sink sits on a
    /// node of the dominant tile type AND every sink is within the table's
    /// radius of the source.
    pub(crate) fn is_uniform_pair(
        &self,
        network: &PipeNetwork,
        src_node: usize,
        sinks: &[(usize, f64)],
    ) -> bool {
        if src_node >= network.tile_type_by_node.len() {
            return false;
        }
        if network.tile_type_by_node[src_node] != self.uniform_tile_type {
            return false;
        }
        let src = &network.nodes[src_node];
        for &(node, demand) in sinks {
            if demand == 0.0 {
                continue;
            }
            if node >= network.tile_type_by_node.len() {
                return false;
            }
            if network.tile_type_by_node[node] != self.uniform_tile_type {
                return false;
            }
            let sink = &network.nodes[node];
            let dx = sink.tile_x - src.tile_x;
            let dy = sink.tile_y - src.tile_y;
            if dx.abs() > self.radius || dy.abs() > self.radius {
                return false;
            }
            let idx = ((dy + self.radius) * self.stride + (dx + self.radius)) as usize;
            if self.dist[idx] == u32::MAX {
                return false;
            }
        }
        true
    }
}

fn dominant_tile_type(network: &PipeNetwork) -> Option<u16> {
    let mut counts: FxHashMap<u16, usize> = FxHashMap::default();
    for &tt in &network.tile_type_by_node {
        *counts.entry(tt).or_insert(0) += 1;
    }
    counts.into_iter().max_by_key(|&(_, c)| c).map(|(tt, _)| tt)
}

/// Dominant-type node nearest the grid center, ties to the lower node index.
fn find_center_uniform_node(network: &PipeNetwork, uniform_tile_type: u16) -> Option<usize> {
    let cx = network.width / 2;
    let cy = network.height / 2;
    let mut best: Option<(usize, i32)> = None;
    for (i, node) in network.nodes.iter().enumerate() {
        if network.tile_type_by_node.get(i).copied() != Some(uniform_tile_type) {
            continue;
        }
        let d = (node.tile_x - cx).abs() + (node.tile_y - cy).abs();
        match best {
            Some((_, bd)) if bd <= d => {}
            _ => best = Some((i, d)),
        }
    }
    best.map(|(i, _)| i)
}
