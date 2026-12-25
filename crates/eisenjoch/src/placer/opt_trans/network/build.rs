//! Builds the pipe network from the routing wires of the chip database.

use rustc_hash::FxHashMap;

use super::super::config::{GraphModel, OptTransPlacerCfg};
use super::super::tile_cache::switch_matrix_costs_by_tile_type;
use super::{Pipe, PipeNetwork};
use crate::chipdb::{ChipDb, WireId};
use crate::context::Context;
use crate::read_packed;

impl PipeNetwork {
    pub(in super::super) fn from_context(ctx: &Context, cfg: &OptTransPlacerCfg) -> Self {
        let chipdb = ctx.chipdb();
        let (width, height) = (chipdb.width(), chipdb.height());
        let mut tile_type_by_node = Vec::with_capacity((width * height) as usize);
        for y in 0..height {
            for x in 0..width {
                let tile_type = chipdb.tile_type_index(chipdb.tile_by_xy(x, y));
                tile_type_by_node.push(tile_type.max(0) as u16);
            }
        }
        let pipes = if cfg.skip_pipes {
            Vec::new()
        } else {
            enumerate_pipes(chipdb, cfg.pipe_cost_exp)
        };
        let switch_costs = if cfg.graph_model == GraphModel::TwoLevelPip {
            switch_matrix_costs_by_tile_type(chipdb)
        } else {
            Vec::new()
        };
        let network = Self::new(width, height, pipes, tile_type_by_node, switch_costs);
        network.report_capacity_by_span();
        network.report_thin_span1_pipes(chipdb);
        network
    }
}

fn is_dead_tile(chipdb: &ChipDb, x: i32, y: i32) -> bool {
    let tile_type = chipdb.tile_type(chipdb.tile_by_xy(x, y));
    tile_type.bels.is_empty() && tile_type.wires.is_empty() && tile_type.pips.is_empty()
}

/// One undirected pipe per tile and positive-half-plane delta, priced at
/// `span^cost_exp`. A wire whose far tap lies in the negative half-plane joins
/// the pipe that starts at its far end, so its capacity sits on the tiles it
/// connects. Tiles without BELs and routing get no pipes.
fn enumerate_pipes(chipdb: &ChipDb, cost_exp: f64) -> Vec<Pipe> {
    let (width, height) = (chipdb.width(), chipdb.height());
    let in_grid = |x: i32, y: i32| (0..width).contains(&x) && (0..height).contains(&y);
    let node = |x: i32, y: i32| (y * width + x) as usize;
    let tiles = || (0..height).flat_map(move |y| (0..width).map(move |x| (x, y)));
    let dead: Vec<bool> = tiles().map(|(x, y)| is_dead_tile(chipdb, x, y)).collect();
    let histograms = build_span_histograms(chipdb);

    let mut wires_by_tile: Vec<SpanHistogram> = vec![SpanHistogram::default(); dead.len()];
    for (x, y) in tiles() {
        let tile = chipdb.tile_by_xy(x, y);
        if dead[node(x, y)] || chipdb.tile_type_index(tile) < 0 {
            continue;
        }
        for (&(dx, dy), &wire_count) in &histograms[chipdb.tile_shape_index(tile) as usize] {
            let (start_x, start_y, dx, dy) = undirected_edge(x, y, dx, dy);
            if in_grid(start_x, start_y) {
                *wires_by_tile[node(start_x, start_y)]
                    .entry((dx, dy))
                    .or_insert(0) += wire_count;
            }
        }
    }

    let mut pipes = Vec::new();
    for (x, y) in tiles() {
        let from = node(x, y);
        if dead[from] {
            continue;
        }
        for ((dx, dy), wire_count) in wires_by_tile[from].drain() {
            let (to_x, to_y) = (x + dx, y + dy);
            if !in_grid(to_x, to_y) || dead[node(to_x, to_y)] {
                continue;
            }
            let span = f64::from(dx.abs() + dy.abs());
            let capacity = (wire_count as f64).max(1.0);
            let base = span.powf(cost_exp);
            pipes.push(Pipe::between(from, node(to_x, to_y), width, base, capacity));
        }
    }
    log::info!(
        "  Pipe network: {width}x{height} tiles ({} without BELs and routing), {} pipes, base cost span^{cost_exp:.2}",
        dead.iter().filter(|&&dead| dead).count(),
        pipes.len(),
    );
    pipes
}

/// The span from `(x, y)` by `(dx, dy)` as its start tile and positive-half-plane
/// delta, so a span and its reverse key the same undirected pipe.
fn undirected_edge(x: i32, y: i32, dx: i32, dy: i32) -> (i32, i32, i32, i32) {
    if dx > 0 || (dx == 0 && dy > 0) {
        (x, y, dx, dy)
    } else {
        (x + dx, y + dy, -dx, -dy)
    }
}

/// Tile-grid `(dx, dy)` -> root-wire count.
type SpanHistogram = FxHashMap<(i32, i32), usize>;

/// Constant (GND/VCC) and global-network wires, which can span the chip and
/// would corrupt the span capacity model. Read from chipdb flags, not names.
fn is_global_network_wire(chipdb: &ChipDb, wire: WireId) -> bool {
    let wire = chipdb.canonical_wire(wire);
    chipdb.wire_info(wire).const_value != 0 || chipdb.global_network().contains(&wire)
}

/// Offset to the farthest tap (first of equals) of the node rooted at this wire,
/// or `None` when the node is global or stays inside the tile.
fn wire_reach(chipdb: &ChipDb, tile: i32, wire_idx: usize) -> Option<(i32, i32)> {
    if is_global_network_wire(chipdb, WireId::new(tile, wire_idx as i32)) {
        return None;
    }
    let node_shape = chipdb.wire_node_shape(tile, wire_idx)?;
    let mut farthest = (0, 0);
    let mut reach = 0;
    for tap in node_shape.tile_wires.get() {
        let dx = i32::from(unsafe { read_packed!(*tap, dx) });
        let dy = i32::from(unsafe { read_packed!(*tap, dy) });
        if dx.abs() + dy.abs() > reach {
            reach = dx.abs() + dy.abs();
            farthest = (dx, dy);
        }
    }
    (reach > 0).then_some(farthest)
}

/// One histogram per tile shape, indexed by `tile_shape_index`. Tiles of one
/// shape share their node roots and tap offsets, so any one of them stands for
/// all. A multi-tile node counts once, in its root tile, at its farthest tap.
fn build_span_histograms(chipdb: &ChipDb) -> Vec<SpanHistogram> {
    let mut representative: Vec<Option<i32>> = vec![None; chipdb.chip_info().tile_shapes.len()];
    for tile in (0..chipdb.num_tiles()).filter(|&tile| chipdb.tile_type_index(tile) >= 0) {
        representative[chipdb.tile_shape_index(tile) as usize].get_or_insert(tile);
    }
    representative
        .into_iter()
        .map(|representative| {
            let mut histogram = SpanHistogram::default();
            if let Some(tile) = representative {
                for wire_idx in 0..chipdb.tile_type(tile).wires.len() {
                    if let Some(span) = wire_reach(chipdb, tile, wire_idx) {
                        *histogram.entry(span).or_insert(0) += 1;
                    }
                }
            }
            histogram
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::undirected_edge;
    use rstest::rstest;

    #[rstest]
    #[case::east_stays((5, 5, 2, 0), (5, 5, 2, 0))]
    #[case::south_stays((5, 5, 0, 3), (5, 5, 0, 3))]
    #[case::east_diagonal_stays((5, 5, 2, -1), (5, 5, 2, -1))]
    #[case::west_moves_to_far_end((5, 5, -2, 0), (3, 5, 2, 0))]
    #[case::north_moves_to_far_end((5, 5, 0, -3), (5, 2, 0, 3))]
    #[case::west_diagonal_moves_to_far_end((5, 5, -1, 3), (4, 8, 1, -3))]
    fn span_keys_the_pipe_between_its_two_ends(
        #[case] span: (i32, i32, i32, i32),
        #[case] want: (i32, i32, i32, i32),
    ) {
        let (x, y, dx, dy) = span;
        assert_eq!(undirected_edge(x, y, dx, dy), want);
    }
}
