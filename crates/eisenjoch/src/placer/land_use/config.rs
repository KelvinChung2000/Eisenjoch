/// Which LUT BELs count as land capacity. A lone 5LUT shares the A1-A5 input
/// wires of its 6LUT, so the legaliser can fill it only when inputs coincide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LutSites {
    SixOnly,
    FiveAndSix,
}

impl LutSites {
    pub fn admits(self, bel_name: &str) -> bool {
        match self {
            Self::SixOnly => !bel_name.ends_with("5LUT"),
            Self::FiveAndSix => true,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct SinkhornCfg {
    pub max_sweeps: usize,
    /// Largest accepted column overload, as a fraction of capacity.
    pub tolerance: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct AnnealCfg {
    pub gamma_start: f64,
    pub gamma_growth: f64,
    pub gamma_max: f64,
    /// Fraction of rows with a zone above 0.9 at which a level ends.
    pub hard_fraction: f64,
    /// Softassign step: kernel `P^(1-step) * exp(-step * beta * G)`.
    pub step: f64,
    /// Self-amplification `gamma_sa` as a fraction of the level's median gradient spread:
    /// the objective gains `-gamma_sa/2 * |P|^2` (Rangarajan et al. 1996).
    pub self_amplification: f64,
    /// Softassign updates at one `beta`, ended early once the mean row L1 change falls below `inner_tolerance`.
    pub inner_max: usize,
    pub inner_tolerance: f64,
}

#[derive(Clone, Debug)]
pub struct LandUseCfg {
    pub seed: u64,
    pub legalization: String,
    pub zone_w: usize,
    pub zone_h: usize,
    pub cost_x: f64,
    pub cost_y: f64,
    pub lut_sites: LutSites,
    pub num_threads: usize,
    pub clique_max_pins: usize,
    pub support_radius: usize,
    pub init_noise: f64,
    pub anneal: AnnealCfg,
    pub sinkhorn: SinkhornCfg,
}

impl Default for LandUseCfg {
    fn default() -> Self {
        Self {
            seed: 1,
            legalization: "pin_access".into(),
            zone_w: 8,
            zone_h: 8,
            cost_x: 1.0,
            cost_y: 2.0,
            lut_sites: LutSites::SixOnly,
            num_threads: 8,
            clique_max_pins: 16,
            support_radius: 1,
            init_noise: 0.05,
            anneal: AnnealCfg {
                gamma_start: 2.0,
                gamma_growth: 1.1,
                gamma_max: 1000.0,
                hard_fraction: 0.95,
                step: 1.0,
                self_amplification: 0.0,
                inner_max: 30,
                inner_tolerance: 0.01,
            },
            sinkhorn: SinkhornCfg {
                max_sweeps: 500,
                tolerance: 1e-2,
            },
        }
    }
}

impl LandUseCfg {
    /// `EISENJOCH_LU_INNER`, `EISENJOCH_LU_SELF_AMP`, `EISENJOCH_LU_GROWTH`, `EISENJOCH_LU_COST_Y`
    /// and `EISENJOCH_LU_GAMMA_START` override the matching fields.
    pub fn apply_env_overrides(&mut self) {
        if let Some(v) = crate::env::var("EISENJOCH_LU_INNER") {
            self.anneal.inner_max = v;
        }
        if let Some(v) = crate::env::var("EISENJOCH_LU_SELF_AMP") {
            self.anneal.self_amplification = v;
        }
        if let Some(v) = crate::env::var("EISENJOCH_LU_GROWTH") {
            self.anneal.gamma_growth = v;
        }
        if let Some(v) = crate::env::var("EISENJOCH_LU_COST_Y") {
            self.cost_y = v;
        }
        if let Some(v) = crate::env::var("EISENJOCH_LU_GAMMA_START") {
            self.anneal.gamma_start = v;
        }
    }
}
