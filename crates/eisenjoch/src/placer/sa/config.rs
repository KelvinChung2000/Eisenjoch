#[derive(Debug, Clone)]
pub struct PlacerSaCfg {
    pub seed: u64,
    /// Temperature multiplier per outer iteration.
    pub cooling_rate: f64,
    /// Inner loop iterations as a multiple of the cell count.
    pub inner_iters_per_cell: i32,
    /// Initial temperature as a multiple of the initial cost.
    pub initial_temp_factor: f64,
    pub min_temp: f64,
    pub slack_redistribution: bool,
    /// Weight of congestion cost relative to HPWL; 0.0 disables it.
    pub congestion_weight: f64,
}

impl Default for PlacerSaCfg {
    fn default() -> Self {
        Self {
            seed: 1,
            cooling_rate: 0.995,
            inner_iters_per_cell: 10,
            initial_temp_factor: 1.5,
            min_temp: 1e-6,
            slack_redistribution: true,
            congestion_weight: 0.0,
        }
    }
}
