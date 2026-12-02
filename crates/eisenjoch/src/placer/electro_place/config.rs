#[derive(Debug, Clone)]
pub struct ElectroPlaceCfg {
    pub seed: u64,
    /// Weighted-average wirelength coefficient; fixed, not annealed.
    pub wl_coeff: f64,
    /// Target utilization for spacer insertion.
    pub target_util: f64,
    pub target_density: f64,
    pub nesterov_step_size: f64,
    pub max_iters: usize,
    /// Legalize every this many iterations.
    pub legalize_interval: usize,
}

impl Default for ElectroPlaceCfg {
    fn default() -> Self {
        Self {
            seed: 1,
            wl_coeff: 0.5,
            target_util: 0.7,
            target_density: 1.0,
            nesterov_step_size: 0.1,
            max_iters: 500,
            legalize_interval: 5,
        }
    }
}
