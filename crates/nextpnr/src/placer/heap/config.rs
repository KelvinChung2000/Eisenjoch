/// Configuration for the HeAP placer.
#[derive(Debug, Clone)]
pub struct PlacerHeapCfg {
    /// RNG seed for reproducibility.
    pub seed: u64,
    pub alpha: f64,
    pub solve_passes: usize,
    pub initial_solve_rounds: usize,
    /// Maximum number of outer iterations.
    pub max_iterations: usize,
    pub stall_limit: usize,
    pub solved_legal_ratio: Option<f64>,
    /// Conjugate gradient solver convergence tolerance.
    pub solver_tolerance: f64,
    /// Maximum CG solver iterations.
    pub max_solver_iters: usize,
    /// Weight for congestion-aware forces (0.0 = no congestion awareness).
    pub congestion_weight: f64,
}

impl Default for PlacerHeapCfg {
    fn default() -> Self {
        Self {
            seed: 1,
            alpha: 0.1,
            solve_passes: 5,
            initial_solve_rounds: 4,
            max_iterations: 20,
            stall_limit: 5,
            solved_legal_ratio: None,
            solver_tolerance: 1e-5,
            max_solver_iters: 100,
            congestion_weight: 0.5,
        }
    }
}
