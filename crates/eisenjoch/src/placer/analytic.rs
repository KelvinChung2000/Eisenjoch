//! Helpers the analytical placers share: which nets count toward the cost, the
//! weighted-average wirelength gradient, and the Nesterov step-size loop.

use crate::context::Context;
use crate::netlist::{CellId, NetId};
use rustc_hash::FxHashMap;

/// Which GND/VCC/clock nets count toward placement cost. Constants are skipped
/// by default: they use local switch-matrix tieoffs, so they would only add
/// phantom anchors.
///
/// - `EISENJOCH_INCLUDE_CONSTANTS=1` counts GND/VCC nets.
/// - `EISENJOCH_EXCLUDE_CLOCKS=1` drops clock-like nets.
/// - `EISENJOCH_OT_INCLUDE_CONSTANTS`, `EISENJOCH_OT_EXCLUDE_CLOCKS` and
///   `EISENJOCH_OT_EXCLUDE_GLOBALS` are aliases of the two above.
#[derive(Clone, Copy, Debug)]
pub struct NetFilter {
    pub skip_constants: bool,
    pub skip_clocks: bool,
}

impl NetFilter {
    pub fn from_env() -> Self {
        let include_const = crate::env::flag("EISENJOCH_INCLUDE_CONSTANTS")
            || crate::env::flag("EISENJOCH_OT_INCLUDE_CONSTANTS");
        let skip_clocks = crate::env::flag("EISENJOCH_EXCLUDE_CLOCKS")
            || crate::env::flag("EISENJOCH_OT_EXCLUDE_CLOCKS")
            || crate::env::flag("EISENJOCH_OT_EXCLUDE_GLOBALS");
        Self {
            skip_constants: !include_const,
            skip_clocks,
        }
    }

    /// Also excludes the net from the HPWL used for acceptance decisions.
    pub fn should_skip(&self, ctx: &Context, net_id: NetId) -> bool {
        let net_name = ctx.name_of(ctx.design.net(net_id).name);
        if self.skip_constants && (net_name == "$PACKER_GND_NET" || net_name == "$PACKER_VCC_NET") {
            return true;
        }
        if self.skip_clocks {
            let lower = net_name.to_ascii_lowercase();
            if lower.contains("clk") || lower.contains("clock") {
                return true;
            }
        }
        false
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SolverCellPositions<'a> {
    pub cell_to_idx: &'a FxHashMap<CellId, usize>,
    pub cell_x: &'a [f64],
    pub cell_y: &'a [f64],
}

/// Accumulate the weighted-average wirelength gradient into `grad_x`/`grad_y`.
pub(crate) fn add_wa_wirelength_gradient(
    ctx: &Context,
    positions: &SolverCellPositions<'_>,
    wl_coeff: f64,
    grad_x: &mut [f64],
    grad_y: &mut [f64],
    net_weights: Option<&FxHashMap<crate::netlist::NetId, f64>>,
) {
    use crate::solver::wa;

    let mut pin_xs = Vec::new();
    let mut pin_ys = Vec::new();
    let mut pin_indices = Vec::new();
    let mut net_grad_x = Vec::new();
    let mut net_grad_y = Vec::new();

    for (net_id, net) in ctx.design.iter_alive_nets() {
        pin_xs.clear();
        pin_ys.clear();
        pin_indices.clear();

        if let Some(driver_pin) = net.driver() {
            collect_pin_position_xy(
                ctx,
                positions,
                driver_pin.cell,
                &mut pin_xs,
                &mut pin_ys,
                &mut pin_indices,
            );
        }

        for user in net.users().iter() {
            collect_pin_position_xy(
                ctx,
                positions,
                user.cell,
                &mut pin_xs,
                &mut pin_ys,
                &mut pin_indices,
            );
        }

        if pin_xs.len() < 2 {
            continue;
        }

        let net_weight = net_weights
            .and_then(|w| w.get(&net_id))
            .copied()
            .unwrap_or(1.0);

        net_grad_x.clear();
        net_grad_x.resize(pin_xs.len(), 0.0);
        net_grad_y.clear();
        net_grad_y.resize(pin_ys.len(), 0.0);
        wa::wa_axis_grad(&pin_xs, wl_coeff, &mut net_grad_x);
        wa::wa_axis_grad(&pin_ys, wl_coeff, &mut net_grad_y);

        for (k, &solver_idx) in pin_indices.iter().enumerate() {
            if solver_idx != usize::MAX {
                grad_x[solver_idx] += net_weight * net_grad_x[k];
                grad_y[solver_idx] += net_weight * net_grad_y[k];
            }
        }
    }
}

fn collect_pin_position_xy(
    ctx: &Context,
    positions: &SolverCellPositions<'_>,
    cell_id: CellId,
    xs: &mut Vec<f64>,
    ys: &mut Vec<f64>,
    indices: &mut Vec<usize>,
) {
    let SolverCellPositions {
        cell_to_idx,
        cell_x,
        cell_y,
    } = *positions;
    if let Some(&idx) = cell_to_idx.get(&cell_id) {
        xs.push(cell_x[idx]);
        ys.push(cell_y[idx]);
        indices.push(idx);
    } else {
        let cell = ctx.design.cell(cell_id);
        if let Some(bel) = cell.bel {
            let loc = ctx.bel(bel).loc();
            xs.push(loc.x as f64);
            ys.push(loc.y as f64);
            indices.push(usize::MAX);
        }
    }
}

/// Per solver index, the sum of `1 / net_degree` over the cell's nets, used as
/// the preconditioner weight.
pub(crate) fn compute_pin_weights(
    ctx: &Context,
    cell_to_idx: &FxHashMap<CellId, usize>,
    n: usize,
) -> Vec<f64> {
    let mut weights = vec![0.0; n];
    for (_, net) in ctx.design.iter_alive_nets() {
        let driver = net.driver();
        let users = net.users();
        let degree = driver.is_some() as usize + users.len();
        if degree < 2 {
            continue;
        }
        let w = 1.0 / degree as f64;
        if let Some(dp) = driver {
            if let Some(&idx) = cell_to_idx.get(&dp.cell) {
                weights[idx] += w;
            }
        }
        for user in users {
            if let Some(&idx) = cell_to_idx.get(&user.cell) {
                weights[idx] += w;
            }
        }
    }
    weights
}

pub(crate) fn clamp_positions(cell_x: &mut [f64], cell_y: &mut [f64], max_x: f64, max_y: f64) {
    for i in 0..cell_x.len() {
        cell_x[i] = cell_x[i].clamp(0.0, max_x);
        cell_y[i] = cell_y[i].clamp(0.0, max_y);
    }
}

pub(crate) fn gradient_norm(grad_x: &[f64], grad_y: &[f64]) -> f64 {
    grad_x
        .iter()
        .chain(grad_y.iter())
        .map(|g| g * g)
        .sum::<f64>()
        .sqrt()
}

#[allow(dead_code)]
const LIPSCHITZ_STEP_MIN: f64 = 1e-2;
#[allow(dead_code)]
const LIPSCHITZ_STEP_MAX: f64 = 0.2;

/// Previous gradients for step-size estimation and the best legalized snapshot
/// for divergence recovery.
pub(crate) struct NesterovLoopState {
    pub prev_grad_x: Vec<f64>,
    pub prev_grad_y: Vec<f64>,
    pub best_metric: f64,
    pub best_iter: usize,
    pub best_positions_x: Vec<f64>,
    pub best_positions_y: Vec<f64>,
}

impl NesterovLoopState {
    pub fn new(initial_x: &[f64], initial_y: &[f64]) -> Self {
        Self {
            prev_grad_x: vec![0.0; initial_x.len()],
            prev_grad_y: vec![0.0; initial_y.len()],
            best_metric: f64::INFINITY,
            best_iter: 0,
            best_positions_x: initial_x.to_vec(),
            best_positions_y: initial_y.to_vec(),
        }
    }

    #[allow(dead_code)]
    pub fn update_step_sizes(
        &mut self,
        nesterov_x: &mut crate::solver::NesterovSolver,
        nesterov_y: &mut crate::solver::NesterovSolver,
        grad_x: &[f64],
        grad_y: &[f64],
    ) {
        let lip_x = nesterov_x.lipschitz_step_size(&self.prev_grad_x, grad_x);
        let lip_y = nesterov_y.lipschitz_step_size(&self.prev_grad_y, grad_y);
        nesterov_x.set_step_size(lip_x.clamp(LIPSCHITZ_STEP_MIN, LIPSCHITZ_STEP_MAX));
        nesterov_y.set_step_size(lip_y.clamp(LIPSCHITZ_STEP_MIN, LIPSCHITZ_STEP_MAX));
    }

    pub fn save_gradients(&mut self, grad_x: &[f64], grad_y: &[f64]) {
        self.prev_grad_x.copy_from_slice(grad_x);
        self.prev_grad_y.copy_from_slice(grad_y);
    }

    /// Returns true if `metric` is a new best.
    pub fn record_metric(
        &mut self,
        metric: f64,
        cell_x: &[f64],
        cell_y: &[f64],
        iter: usize,
    ) -> bool {
        if metric < self.best_metric {
            self.best_metric = metric;
            self.best_iter = iter;
            self.best_positions_x.copy_from_slice(cell_x);
            self.best_positions_y.copy_from_slice(cell_y);
            true
        } else {
            false
        }
    }
}
