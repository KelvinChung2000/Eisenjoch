use log::debug;

use crate::context::Context;
use crate::metrics::total_hpwl;
use crate::placer::legalize::legalize_electro;
use crate::placer::opt_trans::InitStrategy;
use crate::placer::type_aware::TypeAwarePlacement;
use crate::placer::{init, PlacerError, PlacerPipeline};
use crate::solver::NesterovSolver;

use super::config::ElectroPlaceCfg;
use super::density::{overlap_ratio, BinGrid, DensityField};
use super::wirelength::{pin_weights, wirelength_gradient};

const DENSITY_NORM_EPSILON: f64 = 1e-30;
/// Initial density penalty is `DENSITY_ETA * wl_norm / den_norm`.
const DENSITY_ETA: f64 = 0.1;
const DENSITY_GROW_MULT: f64 = 1.025;
/// Penalty above which growth switches from multiplicative to additive.
const DENSITY_GROW_ADDITIVE_THRESHOLD: f64 = 50.0;
const DENSITY_GROW_ADDITIVE: f64 = 1.0;
const OVERLAP_CONVERGE: f64 = 0.1;
/// Sparse designs start with low overlap, so convergence waits for them to spread.
const CONVERGENCE_MIN_ITERS: usize = 20;

const STEP_SIZE_MIN: f64 = 1e-4;
const STEP_SIZE_MAX: f64 = 1.0;

struct AxisDescent {
    solver: NesterovSolver,
    positions: Vec<f64>,
    best_positions: Vec<f64>,
    previous_gradient: Option<Vec<f64>>,
    max_position: f64,
}

impl AxisDescent {
    fn new(positions: Vec<f64>, step_size: f64, extent: i32) -> Self {
        Self {
            solver: NesterovSolver::new(&positions, step_size),
            best_positions: positions.clone(),
            positions,
            previous_gradient: None,
            max_position: f64::from(extent - 1),
        }
    }

    fn clamp_positions(&mut self) {
        for position in &mut self.positions {
            *position = position.clamp(0.0, self.max_position);
        }
    }

    fn look_ahead(&mut self) {
        self.solver.look_ahead_into(&mut self.positions);
        self.clamp_positions();
    }

    /// Returns the L2 norm of the step.
    fn descend(&mut self, gradient: Vec<f64>) -> f64 {
        if let Some(previous) = &self.previous_gradient {
            self.solver
                .adapt_step_size(previous, &gradient, STEP_SIZE_MIN, STEP_SIZE_MAX);
        }
        let step_norm = self.solver.step(&gradient);
        self.previous_gradient = Some(gradient);
        self.solver.clamp_positions_range(0.0, self.max_position);
        step_norm
    }

    fn take_solver_positions(&mut self) {
        self.positions.copy_from_slice(self.solver.positions());
        self.clamp_positions();
    }
}

fn norm([x, y]: &[Vec<f64>; 2]) -> f64 {
    x.iter().chain(y).map(|g| g * g).sum::<f64>().sqrt()
}

/// The penalty for the next iteration. It starts at the first density gradient
/// that is not zero, and then grows.
fn next_penalty(
    penalty: Option<f64>,
    wirelength_gradient: &[Vec<f64>; 2],
    density_gradient: &[Vec<f64>; 2],
) -> Option<f64> {
    match penalty {
        None => {
            let density_norm = norm(density_gradient);
            (density_norm > DENSITY_NORM_EPSILON)
                .then(|| DENSITY_ETA * norm(wirelength_gradient) / density_norm)
        }
        Some(p) if p < DENSITY_GROW_ADDITIVE_THRESHOLD => Some(p * DENSITY_GROW_MULT),
        Some(p) => Some(p + DENSITY_GROW_ADDITIVE),
    }
}

pub fn place_electro(ctx: &mut Context, cfg: &ElectroPlaceCfg) -> Result<(), PlacerError> {
    PlacerPipeline::prepare_discrete(ctx, cfg.seed, InitStrategy::RandomBel)?;
    let type_aware = TypeAwarePlacement::build(ctx, 0, 0);
    let (cell_to_idx, idx_to_cell) = init::collect_movable_cells(ctx);
    let n = idx_to_cell.len();
    if n == 0 {
        return Ok(());
    }
    let mut initial_x = vec![0.0; n];
    let mut initial_y = vec![0.0; n];
    init::init_positions_from_bels(ctx, &idx_to_cell, &mut initial_x, &mut initial_y);

    let (width, height) = (ctx.chipdb().width(), ctx.chipdb().height());
    let grid = BinGrid {
        width: width as usize,
        height: height as usize,
    };
    let mut x = AxisDescent::new(initial_x, cfg.nesterov_step_size, width);
    let mut y = AxisDescent::new(initial_y, cfg.nesterov_step_size, height);
    debug!(
        "ElectroPlace: {n} movable cells, {width}x{height} grid, wl_coeff={}",
        cfg.wl_coeff
    );

    let pin_weights = pin_weights(ctx, &cell_to_idx);
    let mut penalty = None;
    let mut best_hpwl = f64::INFINITY;

    for iter in 0..cfg.max_iters {
        x.look_ahead();
        y.look_ahead();

        let mut gradient =
            wirelength_gradient(ctx, &cell_to_idx, &x.positions, &y.positions, cfg.wl_coeff);
        let density = grid.density(&x.positions, &y.positions);
        let overlap = overlap_ratio(&density);
        let density_gradient = DensityField::solve(grid, &density, cfg.target_density)
            .at_cells(&x.positions, &y.positions);

        penalty = next_penalty(penalty, &gradient, &density_gradient);
        let density_penalty = penalty.unwrap_or(0.0);
        for (gradient, density_gradient) in gradient.iter_mut().zip(&density_gradient) {
            for i in 0..n {
                let preconditioner = (pin_weights[i] + density_penalty).max(1.0);
                gradient[i] =
                    (gradient[i] + density_penalty * density_gradient[i]) / preconditioner;
            }
        }
        let [gradient_x, gradient_y] = gradient;
        let step_x = x.descend(gradient_x);
        let step_y = y.descend(gradient_y);

        if iter % cfg.legalize_interval == 0 || iter == cfg.max_iters - 1 {
            x.take_solver_positions();
            y.take_solver_positions();
            let displacement =
                legalize_electro(ctx, &idx_to_cell, &x.positions, &y.positions, &type_aware)?;
            let hpwl = total_hpwl(ctx);
            if hpwl < best_hpwl {
                best_hpwl = hpwl;
                for axis in [&mut x, &mut y] {
                    axis.best_positions.copy_from_slice(&axis.positions);
                }
            }

            log::info!(
                "ElectroPlace iter {iter}: HPWL={hpwl:.0}, disp={displacement:.1}, step=({step_x:.4},{step_y:.4}), density_p={density_penalty:.3}, overlap={overlap:.4}",
            );

            if iter >= CONVERGENCE_MIN_ITERS && overlap < OVERLAP_CONVERGE {
                log::info!(
                    "ElectroPlace converged at iteration {iter} (overlap {overlap:.4} < {OVERLAP_CONVERGE})"
                );
                break;
            }
        }
    }

    legalize_electro(
        ctx,
        &idx_to_cell,
        &x.best_positions,
        &y.best_positions,
        &type_aware,
    )?;
    PlacerPipeline::validate(ctx)?;
    debug!("ElectroPlace complete");
    Ok(())
}
