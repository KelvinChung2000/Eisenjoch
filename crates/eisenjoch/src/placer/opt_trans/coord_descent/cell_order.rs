//! Orders in which the sweeps visit cells: driver to sink, and by colour.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::net_info::{CellNets, NetInfo};
use crate::placer::opt_trans::config::ColoringCfg;

/// Kahn's sort over driver to sink edges, lowest cell index first. On a cycle
/// the cell with the smallest remaining in-degree goes next.
pub(super) fn topological_order(net_infos: &[NetInfo], n_cells: usize) -> Vec<usize> {
    let mut sink_cells: Vec<Vec<usize>> = vec![Vec::new(); n_cells];
    let mut in_degree = vec![0u32; n_cells];
    for info in net_infos {
        let Some(driver) = info.pins[0].movable_cell() else {
            continue;
        };
        for sink in info.sinks().iter().filter_map(|pin| pin.movable_cell()) {
            if sink != driver {
                sink_cells[driver].push(sink);
                in_degree[sink] += 1;
            }
        }
    }

    let mut order = Vec::with_capacity(n_cells);
    let mut placed = vec![false; n_cells];
    let mut ready: BinaryHeap<Reverse<usize>> = (0..n_cells)
        .filter(|&cell| in_degree[cell] == 0)
        .map(Reverse)
        .collect();
    while order.len() < n_cells {
        let cell = ready.pop().map_or_else(
            || {
                (0..n_cells)
                    .filter(|&cell| !placed[cell])
                    .min_by_key(|&cell| in_degree[cell])
                    .expect("a cell is left to order")
            },
            |Reverse(cell)| cell,
        );
        order.push(cell);
        placed[cell] = true;
        for &next in sink_cells[cell].iter().filter(|&&next| !placed[next]) {
            in_degree[next] -= 1;
            if in_degree[next] == 0 {
                ready.push(Reverse(next));
            }
        }
    }
    order
}

/// Greedy colouring where cells that share a low-fanout net get distinct
/// colours. High-fanout nets are left out: they form cliques that explode the
/// colour count, and their small per-pin pull tolerates staleness.
pub(super) struct CellColoring {
    /// The cells of each colour in ascending order.
    pub(super) cells_by_color: Vec<Vec<usize>>,
    pub(super) high_fanout_nets: usize,
    low_fanout_nets: usize,
    max_degree: usize,
}

impl CellColoring {
    pub(super) fn build(net_infos: &[NetInfo], cell_nets: &CellNets, max_fanout: usize) -> Self {
        let mut high_fanout_nets = 0;
        let conflicts: Vec<Vec<usize>> = net_infos
            .iter()
            .map(|info| {
                let cells: Vec<usize> = info.pins.iter().filter_map(|p| p.movable_cell()).collect();
                if cells.len() > max_fanout {
                    high_fanout_nets += 1;
                    return Vec::new();
                }
                cells
            })
            .collect();

        let n_cells = cell_nets.len();
        let mut approximate_degree = vec![0usize; n_cells];
        for cells in &conflicts {
            for &cell in cells {
                approximate_degree[cell] += cells.len() - 1;
            }
        }
        let mut largest_first: Vec<usize> = (0..n_cells).collect();
        largest_first.sort_unstable_by(|&a, &b| approximate_degree[b].cmp(&approximate_degree[a]));

        let mut color_of: Vec<Option<usize>> = vec![None; n_cells];
        let mut cells_by_color: Vec<Vec<usize>> = Vec::new();
        let mut last_neighbour_of_color: Vec<Option<usize>> = Vec::new();
        for &cell in &largest_first {
            let neighbours = cell_nets[cell].iter().flat_map(|&(net, _)| &conflicts[net]);
            for color in neighbours.filter_map(|&other| color_of[other]) {
                last_neighbour_of_color[color] = Some(cell);
            }
            let free = last_neighbour_of_color
                .iter()
                .position(|&neighbour| neighbour != Some(cell));
            let color = free.unwrap_or_else(|| {
                last_neighbour_of_color.push(None);
                cells_by_color.push(Vec::new());
                cells_by_color.len() - 1
            });
            color_of[cell] = Some(color);
            cells_by_color[color].push(cell);
        }
        for cells in &mut cells_by_color {
            cells.sort_unstable();
        }
        Self {
            cells_by_color,
            high_fanout_nets,
            low_fanout_nets: conflicts.iter().filter(|cells| cells.len() >= 2).count(),
            max_degree: approximate_degree.into_iter().max().unwrap_or(0),
        }
    }
}

/// Prints the colouring statistics and exits.
#[expect(
    clippy::exit,
    reason = "EISENJOCH_OT_COLOR_DIAG measures the colouring instead of placing"
)]
pub(super) fn measure_coloring_and_exit(
    net_infos: &[NetInfo],
    cell_nets: &CellNets,
    cfg: ColoringCfg,
) -> ! {
    let coloring = CellColoring::build(net_infos, cell_nets, cfg.max_fanout);
    let colors = coloring.cells_by_color.len();
    let mut sizes: Vec<usize> = coloring.cells_by_color.iter().map(Vec::len).collect();
    sizes.sort_unstable_by_key(|&size| Reverse(size));
    sizes.truncate(8);
    log::info!(
        "  COLOR_DIAG: cells={} fanout_threshold={} nets_total={} low_fanout_nets={} high_fanout_excluded={} => C={colors} max_degree={} top_color_sizes={sizes:?}",
        cell_nets.len(),
        cfg.max_fanout,
        net_infos.len(),
        coloring.low_fanout_nets,
        coloring.high_fanout_nets,
        coloring.max_degree,
    );
    log::info!(
        "  COLOR_DIAG: colored-GS would need ~C={colors} incremental refreshes/sweep; viable if C is small (tens). Exiting.",
    );
    std::process::exit(0);
}
