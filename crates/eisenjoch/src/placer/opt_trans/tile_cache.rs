//! Span-template BPR cost cache: pipes sharing source tile type, span delta,
//! usage, capacity and base-cost bucket share one cost, plus a per-tile-type
//! switch-matrix cost from chipdb PIPs.

use rustc_hash::FxHashMap;

use super::network::{cost_to_int, Pipe, PipeNetwork, SwitchMatrixCosts, DIST_SCALE};
use super::resistance::ResistanceModel;
use crate::chipdb::{port_key, span_bucket_of, ChipDb, Side, TileTypeTemplate};

#[derive(Eq, PartialEq, Hash)]
struct SpanKey {
    tile_type: u16,
    dx: i32,
    dy: i32,
    usage: u16,
    capacity: u16,
    scaled_base: u16,
}

fn to_u16_bucket(value: f64) -> u16 {
    value.max(0.0).round().min(f64::from(u16::MAX)) as u16
}

impl SpanKey {
    fn new(tile_type: u16, pipe: &Pipe) -> Self {
        Self {
            tile_type,
            dx: pipe.dx,
            dy: pipe.dy,
            usage: to_u16_bucket(pipe.net_count),
            capacity: to_u16_bucket(pipe.capacity),
            scaled_base: to_u16_bucket(pipe.base_resistance * DIST_SCALE),
        }
    }

    /// The BPR cost of the pipe that sits at the centre of this bucket.
    fn wire_cost(&self, resistance: &ResistanceModel, pipe: &Pipe) -> f64 {
        let representative = Pipe {
            net_count: f64::from(self.usage),
            capacity: f64::from(self.capacity),
            base_resistance: f64::from(self.scaled_base) / DIST_SCALE,
            ..pipe.clone()
        };
        resistance.effective_resistance(&representative).max(1e-12)
    }

    fn switch_matrix_cost(&self, network: &PipeNetwork) -> f64 {
        let cost = network
            .switch_costs
            .get(self.tile_type as usize)
            .zip(Side::from_delta(self.dx, self.dy))
            .and_then(|(costs, side)| {
                let span_bucket = span_bucket_of(self.dx.abs() + self.dy.abs());
                costs.get(&port_key(side, span_bucket))
            });
        cost.map_or(0.0, |&cost| f64::from(cost) / DIST_SCALE)
    }
}

pub(super) struct SpanCostTable {
    /// Index into the cost arrays, per pipe.
    pub(super) pipe_entry: Vec<u32>,
    pub(super) costs: Vec<f64>,
    pub(super) costs_int: Vec<u32>,
    /// The switch-matrix part of `costs`.
    pub(super) static_costs: Vec<f64>,
}

impl SpanCostTable {
    pub(super) fn build(network: &PipeNetwork, resistance: &ResistanceModel) -> Self {
        let mut entry_by_key: FxHashMap<SpanKey, u32> = FxHashMap::default();
        let mut table = Self {
            pipe_entry: Vec::with_capacity(network.pipes.len()),
            costs: Vec::new(),
            costs_int: Vec::new(),
            static_costs: Vec::new(),
        };
        for pipe in &network.pipes {
            let key = SpanKey::new(network.tile_type_by_node[pipe.from as usize], pipe);
            let entry = entry_by_key.get(&key).copied().unwrap_or_else(|| {
                let static_cost = key.switch_matrix_cost(network);
                let cost = key.wire_cost(resistance, pipe) + static_cost;
                let entry = table.costs.len() as u32;
                table.costs.push(cost);
                table.costs_int.push(cost_to_int(cost));
                table.static_costs.push(static_cost);
                entry_by_key.insert(key, entry);
                entry
            });
            table.pipe_entry.push(entry);
        }
        table
    }
}

/// Indexed by tile type. Each type uses its first-seen tile instance; a type
/// that no tile uses has no costs.
pub(super) fn switch_matrix_costs_by_tile_type(chipdb: &ChipDb) -> Vec<SwitchMatrixCosts> {
    let mut costs: Vec<Option<SwitchMatrixCosts>> = vec![None; chipdb.num_tile_types()];
    for tile in 0..chipdb.num_tiles() {
        let tile_type = chipdb.tile_type_index(tile);
        if tile_type >= 0 {
            costs[tile_type as usize].get_or_insert_with(|| {
                switch_matrix_costs(&TileTypeTemplate::from_chipdb(chipdb, tile_type, tile))
            });
        }
    }
    costs.into_iter().map(Option::unwrap_or_default).collect()
}

/// Uncongested cost per out port of one tile type to arrive from a neighbour on
/// another side and reach that port. Pipe BPR already prices the load on a
/// tile's wires, so this term carries no usage.
fn switch_matrix_costs(template: &TileTypeTemplate) -> SwitchMatrixCosts {
    let mut costs = SwitchMatrixCosts::default();
    for exit_side in [Side::North, Side::East, Side::South, Side::West] {
        let is_exit = |port: u16| port >> 8 == exit_side as u16;
        let ports = &template.boundary_wires_by_port;
        let entry_wires = ports
            .iter()
            .filter(|(&port, _)| !is_exit(port))
            .flat_map(|(_, wires)| wires.iter().copied());
        let hops = pip_hops(template, entry_wires.collect());
        for (&port, wires) in ports.iter().filter(|(&port, _)| is_exit(port)) {
            let nearest = wires.iter().map(|&wire| hops[wire as usize]).min();
            if let Some(nearest) = nearest.filter(|&hops| hops != u32::MAX) {
                costs.insert(port, nearest.saturating_mul(template.pip_base_cost));
            }
        }
    }
    costs
}

/// PIPs from the nearest start wire to every wire, `u32::MAX` where none leads.
fn pip_hops(template: &TileTypeTemplate, start_wires: Vec<u32>) -> Vec<u32> {
    let mut hops = vec![u32::MAX; template.n_wires];
    for &wire in &start_wires {
        hops[wire as usize] = 0;
    }
    let mut queue = start_wires;
    let mut next = 0;
    while let Some(&wire) = queue.get(next) {
        next += 1;
        let wire = wire as usize;
        let pips = template.pip_offsets[wire] as usize..template.pip_offsets[wire + 1] as usize;
        for &dst in &template.pip_dst[pips] {
            if hops[dst as usize] == u32::MAX {
                hops[dst as usize] = hops[wire] + 1;
                queue.push(dst);
            }
        }
    }
    hops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chipdb::PIP_BASE_COST_INT;
    use rstest::rstest;

    #[rstest]
    #[case(-1.0, 0)]
    #[case(1.49, 1)]
    #[case(1.5, 2)]
    #[case(1e9, u16::MAX)]
    fn buckets_round_and_stay_in_range(#[case] value: f64, #[case] bucket: u16) {
        assert_eq!(to_u16_bucket(value), bucket);
    }

    #[test]
    fn cost_quantization_is_positive() {
        assert_eq!(cost_to_int(0.0), 1);
        assert!(cost_to_int(2.5) > cost_to_int(1.0));
        assert_eq!(cost_to_int(f64::MAX), u32::MAX - 1);
    }

    #[rstest]
    #[case((1, 0), Some(Side::East))]
    #[case((-1, 0), Some(Side::West))]
    #[case((0, 1), Some(Side::South))]
    #[case((0, -1), Some(Side::North))]
    #[case((0, 0), None)]
    #[case::tie_goes_east((1, 1), Some(Side::East))]
    #[case::tie_goes_west((-1, -1), Some(Side::West))]
    fn side_from_delta_follows_the_dominant_axis(
        #[case] delta: (i32, i32),
        #[case] side: Option<Side>,
    ) {
        assert_eq!(Side::from_delta(delta.0, delta.1), side);
    }

    #[test]
    fn span_bucket_of_is_monotone() {
        assert!([1, 3, 6, 12, 50].map(span_bucket_of).is_sorted());
    }

    /// Four wires in a one-way PIP chain, 0 on the west side and 3 on the east.
    fn west_to_east_chain() -> TileTypeTemplate {
        TileTypeTemplate {
            n_wires: 4,
            n_pips: 3,
            pip_offsets: vec![0, 1, 2, 3, 3],
            pip_dst: vec![1, 2, 3],
            pip_base_cost: PIP_BASE_COST_INT,
            boundary_wires_by_port: [
                (port_key(Side::West, 0), vec![0]),
                (port_key(Side::East, 0), vec![3]),
            ]
            .into_iter()
            .collect(),
            boundary_wires_all: vec![0, 3],
        }
    }

    #[test]
    fn switch_matrix_cost_counts_the_pips_to_the_far_side() {
        let costs = switch_matrix_costs(&west_to_east_chain());
        let only_east_is_reachable = [(port_key(Side::East, 0), 3 * PIP_BASE_COST_INT)];
        assert_eq!(costs, only_east_is_reachable.into_iter().collect());
    }

    #[rstest]
    #[case::empty_template(TileTypeTemplate::empty())]
    #[case::no_boundary_wires(TileTypeTemplate {
        boundary_wires_by_port: FxHashMap::default(),
        boundary_wires_all: Vec::new(),
        ..west_to_east_chain()
    })]
    fn templates_without_ports_have_no_switch_matrix_costs(#[case] template: TileTypeTemplate) {
        assert!(switch_matrix_costs(&template).is_empty());
    }
}
