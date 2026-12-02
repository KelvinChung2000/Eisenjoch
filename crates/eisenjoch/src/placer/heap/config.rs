#[derive(Debug, Clone)]
pub struct PlacerHeapCfg {
    pub seed: u64,
    pub alpha: f64,
    pub solve_passes: usize,
    pub initial_solve_rounds: usize,
    pub max_iterations: usize,
    pub stall_limit: usize,
    pub solved_legal_ratio: Option<f64>,
    pub solver_tolerance: f64,
    pub max_solver_iters: usize,
    /// Weight of congestion-aware forces; 0.0 disables them.
    pub congestion_weight: f64,
    /// Target utilisation a spreader region must reach before it is cut.
    pub beta: f32,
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
            beta: 0.9,
        }
    }
}
