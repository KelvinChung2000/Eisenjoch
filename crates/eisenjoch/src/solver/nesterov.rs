//! FISTA-accelerated gradient descent with a Barzilai-Borwein step size.

const GRAD_EPSILON: f64 = 1e-30;

pub struct NesterovSolver {
    x: Vec<f64>,
    x_prev: Vec<f64>,
    step_size: f64,
    fista_t: f64,
}

impl NesterovSolver {
    pub fn new(x: &[f64], step_size: f64) -> Self {
        Self {
            x: x.to_vec(),
            x_prev: x.to_vec(),
            step_size,
            fista_t: 1.0,
        }
    }

    pub fn positions(&self) -> &[f64] {
        &self.x
    }

    fn fista_t_next(&self) -> f64 {
        f64::midpoint(1.0, (1.0 + 4.0 * self.fista_t * self.fista_t).sqrt())
    }

    fn momentum(&self) -> f64 {
        (self.fista_t - 1.0) / self.fista_t_next()
    }

    /// Point where the caller evaluates the gradient for the next [`Self::step`].
    pub fn look_ahead_into(&self, y: &mut [f64]) {
        debug_assert_eq!(y.len(), self.x.len());
        let momentum = self.momentum();
        for i in 0..self.x.len() {
            y[i] = self.x[i] + momentum * (self.x[i] - self.x_prev[i]);
        }
    }

    /// `grad` must be evaluated at [`Self::look_ahead_into`]. Returns the L2 norm of the step.
    pub fn step(&mut self, grad: &[f64]) -> f64 {
        debug_assert_eq!(grad.len(), self.x.len());
        let momentum = self.momentum();
        self.fista_t = self.fista_t_next();

        let mut step_norm_sq = 0.0;
        for i in 0..self.x.len() {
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
        for x in self.x.iter_mut().chain(&mut self.x_prev) {
            *x = x.clamp(lo, hi);
        }
    }

    /// Takes the Barzilai-Borwein BB1 step |Δx·Δx| / |Δx·Δg|, clamped to `[lo, hi]`.
    /// A degenerate Δx·Δg keeps the current step size.
    pub fn adapt_step_size(&mut self, prev_grad: &[f64], curr_grad: &[f64], lo: f64, hi: f64) {
        debug_assert_eq!(prev_grad.len(), self.x.len());
        debug_assert_eq!(curr_grad.len(), self.x.len());

        let mut dx_dx = 0.0;
        let mut dx_dg = 0.0;
        for i in 0..self.x.len() {
            let dx = self.x[i] - self.x_prev[i];
            let dg = curr_grad[i] - prev_grad[i];
            dx_dx += dx * dx;
            dx_dg += dx * dg;
        }
        if dx_dg.abs() < GRAD_EPSILON {
            return;
        }
        self.step_size = (dx_dx / dx_dg).abs().clamp(lo, hi);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn descend_quadratic(solver: &mut NesterovSolver, iterations: usize) {
        let mut gradient = vec![0.0; solver.positions().len()];
        for _ in 0..iterations {
            solver.look_ahead_into(&mut gradient);
            solver.step(&gradient);
        }
    }

    #[test]
    fn quadratic_minimization() {
        let mut solver = NesterovSolver::new(&[5.0, 3.0], 0.1);
        descend_quadratic(&mut solver, 500);
        assert!(solver.positions().iter().all(|x| x.abs() < 1e-3));
    }

    #[test]
    fn convergence_faster_than_gd() {
        let (iterations, step) = (50, 0.05);
        let start: Vec<f64> = (1..=10).map(f64::from).collect();
        let mut nesterov = NesterovSolver::new(&start, step);
        descend_quadratic(&mut nesterov, iterations);
        let mut gradient_descent = start;
        for _ in 0..iterations {
            for x in &mut gradient_descent {
                *x -= step * *x;
            }
        }

        let distance = |positions: &[f64]| positions.iter().map(|x| x * x).sum::<f64>();
        assert!(distance(nesterov.positions()) < distance(&gradient_descent));
    }
}
