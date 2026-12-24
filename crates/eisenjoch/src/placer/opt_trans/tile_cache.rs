//! Span-template BPR cost cache: pipes sharing source tile type, span delta,
//! usage, capacity and base-cost bucket share one cost, plus a per-tile-type
//! switch-matrix cost from chipdb PIPs.

use std::collections::hash_map::Entry;

use rustc_hash::FxHashMap;

use crate::chipdb::{port_key, span_bucket_of, Side, TileLocalWs, TileTypeTemplate};

use super::network::{Pipe, PipeNetwork, DIST_SCALE};
use super::resistance::ResistanceModel;

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub(crate) struct TileSpanCostKey {
    pub tile_type: u16,
    pub dx: i16,
    pub dy: i16,
    pub usage: u16,
    pub capacity: u16,
    pub base_q: u16,
}

#[derive(Clone, Debug, Default)]
pub struct SpanCostStats {
    pub epoch: u64,
    pub lookups: usize,
    pub entries: usize,
    pub hits: usize,
    pub misses: usize,
}

#[derive(Clone, Debug, Default)]
pub struct SpanCostTable {
    pub enabled: bool,
    pub epoch: u64,
    pub pipe_entry: Vec<u32>,
    pub costs: Vec<f64>,
    pub costs_int: Vec<u32>,
    pub static_costs: Vec<f64>,
    pub stats: SpanCostStats,
}

impl SpanCostTable {
    /// Nothing reads `pipe_entry` while the table is disabled, so it holds
    /// no per-pipe storage until a rebuild sizes it.
    pub fn disabled() -> Self {
        Self::default()
    }

    pub fn reset_disabled(&mut self) {
        let epoch = self.epoch;
        *self = Self {
            epoch,
            ..Self::disabled()
        };
    }
}

#[inline]
fn quantize_usage(usage: f64) -> u16 {
    usage.max(0.0).round().min(f64::from(u16::MAX)) as u16
}

#[inline]
fn quantize_capacity(capacity: f64) -> u16 {
    capacity.max(0.0).round().min(f64::from(u16::MAX)) as u16
}

#[inline]
fn quantize_base(base: f64) -> u16 {
    (base.max(0.0) * DIST_SCALE)
        .round()
        .min(f64::from(u16::MAX)) as u16
}

fn key_wire_cost(resistance_model: &ResistanceModel, pipe: &Pipe, key: &TileSpanCostKey) -> f64 {
    let representative = Pipe {
        net_count: f64::from(key.usage),
        capacity: f64::from(key.capacity),
        base_resistance: f64::from(key.base_q) / DIST_SCALE,
        ..pipe.clone()
    };
    resistance_model
        .effective_resistance(&representative)
        .max(1e-12)
}

#[inline]
fn quantize_cost_int(cost: f64) -> u32 {
    let scaled = (cost.max(1e-12) * DIST_SCALE).round();
    if scaled >= f64::from(u32::MAX) {
        u32::MAX - 1
    } else {
        (scaled as u32).max(1)
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct SwitchMatrixStats {
    pub unique_tile_types: usize,
    pub switch_lookups: usize,
    pub switch_cache_hits: usize,
    pub dijkstra_calls: usize,
    pub dijkstra_total_us: u128,
}

/// Span-cost table plus an additive switch-matrix cost from chipdb PIPs.
pub(crate) fn rebuild_span_cost_table_pip(
    network: &mut PipeNetwork,
    resistance_model: &ResistanceModel,
) -> SwitchMatrixStats {
    let n_pipes = network.pipes.len();
    let mut map: FxHashMap<TileSpanCostKey, u32> = FxHashMap::default();
    let mut costs = Vec::new();
    let mut costs_int = Vec::new();
    let mut static_costs = Vec::new();
    let mut pipe_entry = std::mem::take(&mut network.span_cost_table.pipe_entry);
    pipe_entry.resize(n_pipes, u32::MAX);

    let mut sm_cache: FxHashMap<u16, FxHashMap<u16, u32>> = FxHashMap::default();
    let mut ws = TileLocalWs::new();
    let mut stats = SwitchMatrixStats::default();

    for (pipe_idx, pipe) in network.pipes.iter().enumerate() {
        let (dx, dy) = network.pipe_delta(pipe_idx);
        let tile_type = network.tile_type_by_node[pipe.from as usize];
        let key = TileSpanCostKey {
            tile_type,
            dx: dx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            dy: dy.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            usage: quantize_usage(pipe.net_count),
            capacity: quantize_capacity(pipe.capacity),
            base_q: quantize_base(pipe.base_resistance),
        };
        let entry = if let Some(&entry) = map.get(&key) {
            entry
        } else {
            let wire_cost = key_wire_cost(resistance_model, pipe, &key);

            stats.switch_lookups += 1;
            match sm_cache.entry(tile_type) {
                Entry::Occupied(_) => stats.switch_cache_hits += 1,
                Entry::Vacant(slot) => {
                    let empty = TileTypeTemplate::empty();
                    let template = network
                        .tile_templates
                        .get(tile_type as usize)
                        .unwrap_or(&empty);
                    let t0 = std::time::Instant::now();
                    slot.insert(compute_switch_matrix_costs(template, &mut ws));
                    stats.dijkstra_total_us += t0.elapsed().as_micros();
                    stats.dijkstra_calls += 1;
                }
            }
            let port_map = &sm_cache[&tile_type];
            stats.unique_tile_types = sm_cache.len();

            let sm_cost_int = if let Some(side) = Side::from_delta(dx, dy) {
                let span_bucket = span_bucket_of(dx.abs() + dy.abs());
                port_map
                    .get(&port_key(side, span_bucket))
                    .copied()
                    .unwrap_or(0)
            } else {
                0
            };
            let sm_cost_f = f64::from(sm_cost_int) / DIST_SCALE;

            let total_cost = wire_cost + sm_cost_f;
            let entry = costs.len() as u32;
            costs.push(total_cost);
            costs_int.push(quantize_cost_int(total_cost));
            static_costs.push(sm_cost_f);
            map.insert(key, entry);
            entry
        };
        pipe_entry[pipe_idx] = entry;
    }

    let misses = costs.len();
    let hits = n_pipes.saturating_sub(misses);
    let epoch = network.span_cost_table.epoch.wrapping_add(1);
    network.span_cost_table = SpanCostTable {
        enabled: true,
        epoch,
        pipe_entry,
        costs,
        costs_int,
        static_costs,
        stats: SpanCostStats {
            epoch,
            lookups: n_pipes,
            entries: misses,
            hits,
            misses,
        },
    };
    stats
}

pub(crate) fn rebuild_span_cost_table(
    network: &mut PipeNetwork,
    resistance_model: &ResistanceModel,
) {
    let n_pipes = network.pipes.len();
    let mut map: FxHashMap<TileSpanCostKey, u32> = FxHashMap::default();
    let mut costs = Vec::new();
    let mut costs_int = Vec::new();
    let mut static_costs = Vec::new();
    let mut pipe_entry = std::mem::take(&mut network.span_cost_table.pipe_entry);
    pipe_entry.resize(n_pipes, u32::MAX);

    for (pipe_idx, pipe) in network.pipes.iter().enumerate() {
        let (dx, dy) = network.pipe_delta(pipe_idx);
        let key = TileSpanCostKey {
            tile_type: network.tile_type_by_node[pipe.from as usize],
            dx: dx.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            dy: dy.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16,
            usage: quantize_usage(pipe.net_count),
            capacity: quantize_capacity(pipe.capacity),
            base_q: quantize_base(pipe.base_resistance),
        };
        let entry = if let Some(&entry) = map.get(&key) {
            entry
        } else {
            let cost = key_wire_cost(resistance_model, pipe, &key);
            let entry = costs.len() as u32;
            costs.push(cost);
            costs_int.push(quantize_cost_int(cost));
            static_costs.push(0.0);
            map.insert(key, entry);
            entry
        };
        pipe_entry[pipe_idx] = entry;
    }

    let misses = costs.len();
    let hits = n_pipes.saturating_sub(misses);
    let epoch = network.span_cost_table.epoch.wrapping_add(1);
    network.span_cost_table = SpanCostTable {
        enabled: true,
        epoch,
        pipe_entry,
        costs,
        costs_int,
        static_costs,
        stats: SpanCostStats {
            epoch,
            lookups: n_pipes,
            entries: misses,
            hits,
            misses,
        },
    };
}

fn side_byte_of_port_key(port: u16) -> u8 {
    (port >> 8) as u8
}

fn side_of_port_key(port: u16) -> Option<Side> {
    match side_byte_of_port_key(port) {
        0 => Some(Side::North),
        1 => Some(Side::East),
        2 => Some(Side::South),
        3 => Some(Side::West),
        _ => None,
    }
}

/// Uncongested switch-matrix cost per out port of one tile type. Pipe BPR
/// already prices the load on a tile's wires, so this term carries no usage.
/// One search per present `out_side`, seeded from boundary wires on the other
/// sides, so the cost is to arrive from a neighbour and reach the out port.
pub(crate) fn compute_switch_matrix_costs(
    template: &TileTypeTemplate,
    ws: &mut TileLocalWs,
) -> FxHashMap<u16, u32> {
    let mut out: FxHashMap<u16, u32> = FxHashMap::default();
    if template.n_wires == 0 || template.n_pips == 0 || template.boundary_wires_all.is_empty() {
        return out;
    }

    let mut sides_present: Vec<Side> = Vec::new();
    for &port in template.boundary_wires_by_port.keys() {
        let Some(side) = side_of_port_key(port) else {
            continue;
        };
        if !sides_present.contains(&side) {
            sides_present.push(side);
        }
    }

    for target_side in sides_present {
        ws.reset(template.n_wires);
        let mut frontier: Vec<u32> = Vec::new();
        let mut next_frontier: Vec<u32> = Vec::new();
        let mut seeded = 0usize;
        for (&port, wires) in &template.boundary_wires_by_port {
            let port_side = side_byte_of_port_key(port);
            if port_side == target_side as u8 {
                continue;
            }
            for &w in wires {
                let wu = w as usize;
                if wu < ws.dist.len() && ws.dist[wu] != 0 {
                    ws.dist[wu] = 0;
                    frontier.push(w);
                    seeded += 1;
                }
            }
        }
        if seeded == 0 {
            continue;
        }

        let mut hop: u32 = 0;
        while !frontier.is_empty() {
            let next_hop = hop + 1;
            for &node in &frontier {
                let node_u = node as usize;
                let start = template.pip_offsets[node_u] as usize;
                let end = template.pip_offsets[node_u + 1] as usize;
                for &dst in &template.pip_dst[start..end] {
                    let du = dst as usize;
                    if du >= ws.dist.len() {
                        continue;
                    }
                    if next_hop < ws.dist[du] {
                        ws.dist[du] = next_hop;
                        next_frontier.push(dst);
                    }
                }
            }
            std::mem::swap(&mut frontier, &mut next_frontier);
            next_frontier.clear();
            hop = next_hop;
        }

        for (&port, wires) in &template.boundary_wires_by_port {
            let port_side = side_byte_of_port_key(port);
            if port_side != target_side as u8 {
                continue;
            }
            let mut best_hops = u32::MAX;
            for &w in wires {
                let wu = w as usize;
                if wu < ws.dist.len() && ws.dist[wu] < best_hops {
                    best_hops = ws.dist[wu];
                }
            }
            if best_hops != u32::MAX {
                out.insert(port, best_hops.saturating_mul(template.pip_base_cost));
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chipdb::PIP_BASE_COST_INT;

    #[test]
    fn usage_quantization_is_non_negative() {
        assert_eq!(quantize_usage(-1.0), 0);
        assert_eq!(quantize_usage(1.49), 1);
        assert_eq!(quantize_usage(1.5), 2);
    }

    #[test]
    fn cost_quantization_is_positive() {
        assert_eq!(quantize_cost_int(0.0), 1);
        assert!(quantize_cost_int(2.5) > quantize_cost_int(1.0));
    }

    #[test]
    fn side_from_delta_classifies_cardinals() {
        assert_eq!(Side::from_delta(1, 0), Some(Side::East));
        assert_eq!(Side::from_delta(-1, 0), Some(Side::West));
        assert_eq!(Side::from_delta(0, 1), Some(Side::South));
        assert_eq!(Side::from_delta(0, -1), Some(Side::North));
        assert_eq!(Side::from_delta(0, 0), None);
        // Dominant-axis tiebreak: |dx| == |dy| goes to east/west.
        assert_eq!(Side::from_delta(1, 1), Some(Side::East));
        assert_eq!(Side::from_delta(-1, -1), Some(Side::West));
    }

    #[test]
    fn span_bucket_of_is_monotone() {
        assert!(span_bucket_of(1) <= span_bucket_of(3));
        assert!(span_bucket_of(3) <= span_bucket_of(6));
        assert!(span_bucket_of(6) <= span_bucket_of(12));
        assert!(span_bucket_of(12) <= span_bucket_of(50));
    }

    #[test]
    fn empty_template_has_no_pips() {
        let t = TileTypeTemplate::empty();
        assert_eq!(t.n_wires, 0);
        assert_eq!(t.n_pips, 0);
        assert_eq!(t.pip_offsets, vec![0]);
        assert!(t.pip_dst.is_empty());
        assert!(t.boundary_wires_by_port.is_empty());
        assert!(t.boundary_wires_all.is_empty());
    }

    /// Build a hand-crafted template: 4 wires in a line (0 -> 1 -> 2 -> 3),
    /// with wire 0 and wire 3 as boundary ports (0 on west, 3 on east), each
    /// in span-bucket 0.
    fn make_toy_template() -> TileTypeTemplate {
        let n_wires = 4;
        let pip_offsets = vec![0u32, 1, 2, 3, 3];
        let pip_dst = vec![1u32, 2, 3];
        let mut boundary_wires_by_port: FxHashMap<u16, Vec<u32>> = FxHashMap::default();
        boundary_wires_by_port.insert(port_key(Side::West, 0), vec![0]);
        boundary_wires_by_port.insert(port_key(Side::East, 0), vec![3]);
        TileTypeTemplate {
            n_wires,
            n_pips: 3,
            pip_offsets,
            pip_dst,
            pip_base_cost: PIP_BASE_COST_INT,
            boundary_wires_by_port,
            boundary_wires_all: vec![0, 3],
        }
    }

    #[test]
    fn switch_matrix_walks_pips_to_reach_opposite_side() {
        // West port (wire 0) to East port (wire 3) is 3 PIP hops at
        // PIP_BASE_COST_INT: 3 × 10 = 30.
        let t = make_toy_template();
        let mut ws = TileLocalWs::new();
        let costs = compute_switch_matrix_costs(&t, &mut ws);
        let east = port_key(Side::East, 0);
        let west = port_key(Side::West, 0);
        assert_eq!(costs.get(&east).copied(), Some(30));
        // Cost to reach West exit via PIPs from East entry: the template is a
        // one-way chain, so this should be unreachable (no entry in the map).
        assert_eq!(costs.get(&west).copied(), None);
    }

    #[test]
    fn switch_matrix_cost_returns_empty_for_empty_template() {
        let t = TileTypeTemplate::empty();
        let mut ws = TileLocalWs::new();
        let costs = compute_switch_matrix_costs(&t, &mut ws);
        assert!(costs.is_empty());
    }

    #[test]
    fn switch_matrix_cost_handles_missing_boundary_wires() {
        // Template with PIPs but no boundary classifications (e.g. a routing
        // tile whose wires all live entirely inside the tile). Should return
        // an empty cost map without panicking.
        let t = TileTypeTemplate {
            n_wires: 3,
            n_pips: 2,
            pip_offsets: vec![0, 1, 2, 2],
            pip_dst: vec![1, 2],
            pip_base_cost: PIP_BASE_COST_INT,
            boundary_wires_by_port: FxHashMap::default(),
            boundary_wires_all: Vec::new(),
        };
        let mut ws = TileLocalWs::new();
        let costs = compute_switch_matrix_costs(&t, &mut ws);
        assert!(costs.is_empty());
    }
}
