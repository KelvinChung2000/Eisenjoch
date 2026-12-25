use crate::context::Context;
use crate::netlist::{CellId, NetInfo};
use crate::solver::wa_axis_grad;
use rustc_hash::FxHashMap;

fn net_cells(net: &NetInfo) -> impl Iterator<Item = CellId> + '_ {
    let driver = net.driver().map(|pin| pin.cell);
    driver
        .into_iter()
        .chain(net.users().iter().map(|user| user.cell))
}

/// Weighted-average wirelength gradient at `cell_x`, `cell_y`. A placed cell
/// outside `cell_to_idx` pulls from its BEL.
pub(super) fn wirelength_gradient(
    ctx: &Context,
    cell_to_idx: &FxHashMap<CellId, usize>,
    cell_x: &[f64],
    cell_y: &[f64],
    wl_coeff: f64,
) -> [Vec<f64>; 2] {
    let mut grad = [vec![0.0; cell_x.len()], vec![0.0; cell_y.len()]];
    let mut pin_positions = [Vec::new(), Vec::new()];
    let mut pin_indices = Vec::new();
    let mut net_grad = Vec::new();

    for (_, net) in ctx.design.iter_alive_nets() {
        pin_positions.iter_mut().for_each(Vec::clear);
        pin_indices.clear();
        for cell in net_cells(net) {
            let index = cell_to_idx.get(&cell).copied();
            let (x, y) = if let Some(i) = index {
                (cell_x[i], cell_y[i])
            } else if let Some(loc) = ctx.cell_loc(cell) {
                (f64::from(loc.x), f64::from(loc.y))
            } else {
                continue;
            };
            pin_positions[0].push(x);
            pin_positions[1].push(y);
            pin_indices.push(index);
        }
        if pin_indices.len() < 2 {
            continue;
        }

        for (positions, grad) in pin_positions.iter().zip(&mut grad) {
            net_grad.clear();
            net_grad.resize(positions.len(), 0.0);
            wa_axis_grad(positions, wl_coeff, &mut net_grad);
            for (index, pin_grad) in pin_indices.iter().zip(&net_grad) {
                if let Some(i) = *index {
                    grad[i] += pin_grad;
                }
            }
        }
    }
    grad
}

/// Per solver index, the sum of `1 / net_degree` over the cell's nets, used as
/// the preconditioner weight.
pub(super) fn pin_weights(ctx: &Context, cell_to_idx: &FxHashMap<CellId, usize>) -> Vec<f64> {
    let mut weights = vec![0.0; cell_to_idx.len()];
    for (_, net) in ctx.design.iter_alive_nets() {
        let degree = net_cells(net).count();
        if degree < 2 {
            continue;
        }
        for cell in net_cells(net) {
            if let Some(&i) = cell_to_idx.get(&cell) {
                weights[i] += 1.0 / degree as f64;
            }
        }
    }
    weights
}
