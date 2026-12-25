//! The order in which the sequential sweep visits cells: driver to sink.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::net_info::NetInfo;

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
