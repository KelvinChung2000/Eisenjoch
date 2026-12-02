//! FISTA-accelerated gradient descent with Lipschitz step estimation and adaptive restart.

const GRAD_EPSILON: f64 = 1e-30;

pub struct NesterovSolver {
    x: Vec<f64>,
    x_prev: Vec<f64>,
    step_size: f64,
    iter: usize,
    /// FISTA sequence parameter, starting at 1.0.
    a: f64,
}

impl NesterovSolver {
    pub fn new(n: usize, step_size: f64) -> Self {
        Self {
            x: vec![0.0; n],
            x_prev: vec![0.0; n],
            step_size,
            iter: 0,
            a: 1.0,
        }
    }

    /// `grad` must be evaluated at [`Self::look_ahead`]. Returns the L2 norm of the step.
    pub fn step(&mut self, grad: &[f64]) -> f64 {
        let n = self.x.len();
        debug_assert_eq!(grad.len(), n);

        self.iter += 1;

        let a_next = (1.0 + (1.0 + 4.0 * self.a * self.a).sqrt()) / 2.0;
        let momentum = (self.a - 1.0) / a_next;
        self.a = a_next;

        let mut step_norm_sq = 0.0;
        for i in 0..n {
            let x_old = self.x[i];
            let y = self.x[i] + momentum * (self.x[i] - self.x_prev[i]);
            let x_new = y - self.step_size * grad[i];
            self.x_prev[i] = x_old;
            self.x[i] = x_new;
            let delta = x_new - x_old;
            step_norm_sq += delta * delta;
        }

        step_norm_sq.sqrt()
    }

    /// Clamps both the current and the previous positions.
    pub fn clamp_positions_range(&mut self, lo: f64, hi: f64) {
        for i in 0..self.x.len() {
            self.x[i] = self.x[i].clamp(lo, hi);
            self.x_prev[i] = self.x_prev[i].clamp(lo, hi);
        }
    }

    fn momentum(&self) -> f64 {
        if self.iter == 0 {
            0.0
        } else {
            let a_next = (1.0 + (1.0 + 4.0 * self.a * self.a).sqrt()) / 2.0;
            (self.a - 1.0) / a_next
        }
    }

    /// Point where the caller evaluates the gradient for the next [`Self::step`].
    pub fn look_ahead(&self) -> Vec<f64> {
        let mut y = vec![0.0; self.x.len()];
        self.look_ahead_into(&mut y);
        y
    }

    pub fn look_ahead_into(&self, y: &mut [f64]) {
        debug_assert_eq!(y.len(), self.x.len());
        let momentum = self.momentum();
        for i in 0..self.x.len() {
            y[i] = self.x[i] + momentum * (self.x[i] - self.x_prev[i]);
        }
    }

    pub fn positions(&self) -> &[f64] {
        &self.x
    }

    pub fn positions_mut(&mut self) -> &mut [f64] {
        &mut self.x
    }

    /// Also resets the previous positions, dropping momentum.
    pub fn set_positions(&mut self, x: &[f64]) {
        debug_assert_eq!(x.len(), self.x.len());
        self.x.copy_from_slice(x);
        self.x_prev.copy_from_slice(x);
    }

    /// Restarts momentum when grad · (x - x_prev) > 0, i.e. momentum opposes descent.
    pub fn adaptive_restart(&mut self, grad: &[f64]) {
        let n = self.x.len();
        debug_assert_eq!(grad.len(), n);

        let mut dot = 0.0;
        for i in 0..n {
            dot += grad[i] * (self.x[i] - self.x_prev[i]);
        }

        if dot > 0.0 {
            self.x_prev.copy_from_slice(&self.x);
            self.iter = 0;
            self.a = 1.0;
        }
    }

    pub fn step_size(&self) -> f64 {
        self.step_size
    }

    pub fn set_step_size(&mut self, step_size: f64) {
        self.step_size = step_size;
    }

    pub fn iter_count(&self) -> usize {
        self.iter
    }

    pub fn len(&self) -> usize {
        self.x.len()
    }

    pub fn is_empty(&self) -> bool {
        self.x.is_empty()
    }

    /// ‖Δx‖ / ‖Δgrad‖, an estimate of 1/L for the gradient's Lipschitz constant L.
    pub fn lipschitz_step_size(&self, prev_grad: &[f64], curr_grad: &[f64]) -> f64 {
        let n = self.x.len();
        debug_assert_eq!(prev_grad.len(), n);
        debug_assert_eq!(curr_grad.len(), n);

        let mut dx_norm_sq = 0.0;
        let mut dg_norm_sq = 0.0;
        for i in 0..n {
            let dx = self.x[i] - self.x_prev[i];
            let dg = curr_grad[i] - prev_grad[i];
            dx_norm_sq += dx * dx;
            dg_norm_sq += dg * dg;
        }

        let dg_norm = dg_norm_sq.sqrt();
        if dg_norm > GRAD_EPSILON {
            dx_norm_sq.sqrt() / dg_norm
        } else {
            self.step_size
        }
    }

    /// Barzilai-Borwein BB1 step |Δx·Δx| / |Δx·Δg|; `None` when degenerate.
    pub fn bb_step_size(&self, prev_grad: &[f64], curr_grad: &[f64]) -> Option<f64> {
        let n = self.x.len();
        debug_assert_eq!(prev_grad.len(), n);
        debug_assert_eq!(curr_grad.len(), n);

        let mut dx_dx = 0.0;
        let mut dx_dg = 0.0;
        for i in 0..n {
            let dx = self.x[i] - self.x_prev[i];
            let dg = curr_grad[i] - prev_grad[i];
            dx_dx += dx * dx;
            dx_dg += dx * dg;
        }

        if dx_dg.abs() < GRAD_EPSILON {
            None
        } else {
            Some((dx_dx / dx_dg).abs())
        }
    }

    pub fn fista_param(&self) -> f64 {
        self.a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quadratic_minimization() {
        let mut solver = NesterovSolver::new(2, 0.1);
        solver.set_positions(&[5.0, 3.0]);

        for _ in 0..500 {
            let y = solver.look_ahead();
            let grad = vec![y[0], y[1]];
            solver.step(&grad);
        }

        let pos = solver.positions();
        assert!(pos[0].abs() < 1e-3, "x0 = {}", pos[0]);
        assert!(pos[1].abs() < 1e-3, "x1 = {}", pos[1]);
    }

    #[test]
    fn convergence_faster_than_gd() {
        let n = 10;
        let iters = 50;
        let step = 0.05;

        let mut nesterov = NesterovSolver::new(n, step);
        let init: Vec<f64> = (0..n).map(|i| (i + 1) as f64).collect();
        nesterov.set_positions(&init);

        for _ in 0..iters {
            let y = nesterov.look_ahead();
            nesterov.step(&y);
        }

        let nesterov_dist: f64 = nesterov.positions().iter().map(|x| x * x).sum();

        let mut gd = NesterovSolver::new(n, step);
        gd.set_positions(&init);

        for _ in 0..iters {
            let grad: Vec<f64> = gd.positions().to_vec();
            let new_pos: Vec<f64> = gd
                .positions()
                .iter()
                .zip(grad.iter())
                .map(|(x, g)| x - step * g)
                .collect();
            gd.set_positions(&new_pos);
        }

        let gd_dist: f64 = gd.positions().iter().map(|x| x * x).sum();

        assert!(
            nesterov_dist < gd_dist,
            "Nesterov ({}) should converge faster than GD ({})",
            nesterov_dist,
            gd_dist
        );
    }

    #[test]
    fn adaptive_restart_resets_momentum() {
        let mut solver = NesterovSolver::new(2, 0.1);
        solver.set_positions(&[1.0, 1.0]);
        solver.step(&[0.1, 0.1]);
        assert!(solver.iter_count() > 0);
        assert!(solver.fista_param() > 1.0);

        let disp = [
            solver.positions()[0] - solver.x_prev[0],
            solver.positions()[1] - solver.x_prev[1],
        ];
        solver.adaptive_restart(&disp);
        assert_eq!(solver.iter_count(), 0);
        assert!(
            (solver.fista_param() - 1.0).abs() < 1e-10,
            "FISTA param should reset to 1.0"
        );
    }

    #[test]
    fn zero_variables() {
        let solver = NesterovSolver::new(0, 0.1);
        assert!(solver.is_empty());
        assert_eq!(solver.len(), 0);
    }
}
