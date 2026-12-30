use crate::chipdb::BelId;
use crate::context::{Context, LutBel};
use crate::placer::LegalizerKind;

/// Which LUT BELs count as land capacity. `WideOnly` matches the pin_access
/// legaliser, which leaves the narrow half of most fractured LUTs empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LutCapacity {
    WideOnly,
    All,
}

impl LutCapacity {
    pub fn admits(self, ctx: &Context, bel: BelId) -> bool {
        match self {
            Self::WideOnly => {
                let lut = ctx.device().lut_bel(ctx.chipdb(), bel);
                !lut.is_some_and(LutBel::is_narrow)
            }
            Self::All => true,
        }
    }
}

/// Where the net criticalities of the timing term come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CriticalityEstimate {
    /// RustSTA with zero interconnect delay, timed once before the first zone level.
    Ideal,
    /// `Ideal` at the first level, then RustSTA on zone-centroid delays before each finer level.
    ZonePlaced,
}

/// How criticality enters the interaction weights.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TimingWeighting {
    /// Scales every trip of a net by `1 + weight * crit^exponent`, as HeAP does.
    PerNet { weight: f64, exponent: f64 },
    /// Adds trips in proportion to `crit^exponent` on each driver-to-sink connection. Together they
    /// weigh `share` times the wirelength trips, and the exponent grows as the zones shrink.
    PerConnection { share: f64 },
}

impl TimingWeighting {
    /// Panics unless `share` is finite and positive.
    pub fn per_connection(share: f64) -> Self {
        assert!(
            share.is_finite() && share > 0.0,
            "the connection share must be finite and positive, got {share}"
        );
        Self::PerConnection { share }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimingTerm {
    pub estimate: CriticalityEstimate,
    pub weighting: TimingWeighting,
}

impl TimingTerm {
    /// Upstream HeAP's default `placerHeap/criticalityExponent`.
    pub const UPSTREAM_EXPONENT: f64 = 2.0;

    /// Weighs per net. Panics unless `weight` is finite and positive.
    pub fn new(estimate: CriticalityEstimate, weight: f64) -> Self {
        assert!(
            weight.is_finite() && weight > 0.0,
            "timing weight must be finite and positive, got {weight}"
        );
        Self {
            estimate,
            weighting: TimingWeighting::PerNet {
                weight,
                exponent: Self::UPSTREAM_EXPONENT,
            },
        }
    }
}

/// Groups lone flip-flops of one control set into sites when the first zone level is short of sites.
/// Sites then carry a price of at most `price_cap` times the level's median gradient spread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SiteGrouping {
    pub price_cap: f64,
}

impl SiteGrouping {
    /// Panics unless `price_cap` is finite and not negative.
    pub fn new(price_cap: f64) -> Self {
        assert!(
            price_cap.is_finite() && price_cap >= 0.0,
            "the site price cap must be finite and not negative, got {price_cap}"
        );
        Self { price_cap }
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
    /// First zone level, 0 the coarsest, whose updates stop at the least free energy along their
    /// step (Evans 1976). `None` takes every full step.
    pub line_search_from: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct LandUseCfg {
    pub seed: u64,
    pub legalization: LegalizerKind,
    pub zone_w: usize,
    pub zone_h: usize,
    /// Side of the finest zone level; its argmax zone centroids go to the legaliser.
    pub finest_zone: usize,
    pub cost_x: f64,
    pub cost_y: f64,
    pub lut_capacity: LutCapacity,
    pub num_threads: usize,
    pub clique_max_pins: usize,
    pub support_radius: usize,
    pub init_noise: f64,
    pub anneal: AnnealCfg,
    pub sinkhorn: SinkhornCfg,
    pub site_grouping: Option<SiteGrouping>,
    pub timing: Option<TimingTerm>,
}

impl Default for LandUseCfg {
    fn default() -> Self {
        Self {
            seed: 1,
            legalization: LegalizerKind::PinAccess,
            zone_w: 16,
            zone_h: 16,
            finest_zone: 2,
            cost_x: 1.0,
            cost_y: 2.0,
            lut_capacity: LutCapacity::WideOnly,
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
                inner_max: 8,
                inner_tolerance: 0.01,
                line_search_from: None,
            },
            sinkhorn: SinkhornCfg {
                max_sweeps: 5000,
                tolerance: 1e-2,
            },
            site_grouping: None,
            timing: None,
        }
    }
}

fn override_from_env<T>(name: &str, field: &mut T)
where
    T: std::str::FromStr<Err: std::fmt::Display>,
{
    if let Some(value) = crate::env::var(name) {
        *field = value;
    }
}

impl LandUseCfg {
    /// Each `EISENJOCH_LU_*` variable overrides the field it is assigned to. `EISENJOCH_LU_ZONE` sets
    /// both sides of the first zone level, and `EISENJOCH_LU_LINE` counts zone levels from 1, with 0
    /// for no line search. `EISENJOCH_LU_CONN` above 0 weighs timing per connection with that share.
    /// `EISENJOCH_LU_CRIT_EXP` and `EISENJOCH_LU_CONN` panic without a timing term they can apply to.
    pub fn apply_env_overrides(&mut self) {
        override_from_env("EISENJOCH_LU_INNER", &mut self.anneal.inner_max);
        override_from_env("EISENJOCH_LU_STEP", &mut self.anneal.step);
        override_from_env("EISENJOCH_LU_SELF_AMP", &mut self.anneal.self_amplification);
        override_from_env("EISENJOCH_LU_GROWTH", &mut self.anneal.gamma_growth);
        override_from_env("EISENJOCH_LU_COST_Y", &mut self.cost_y);
        override_from_env("EISENJOCH_LU_GAMMA_START", &mut self.anneal.gamma_start);
        override_from_env("EISENJOCH_LU_FINEST", &mut self.finest_zone);
        if let Some(v) = crate::env::var::<usize>("EISENJOCH_LU_LINE") {
            self.anneal.line_search_from = v.checked_sub(1);
        }
        if let Some(v) = crate::env::var("EISENJOCH_LU_ZONE") {
            (self.zone_w, self.zone_h) = (v, v);
        }
        if let Some(v) = crate::env::var("EISENJOCH_LU_GROUP") {
            self.site_grouping = Some(SiteGrouping::new(v));
        }
        if let Some(share) = crate::env::var("EISENJOCH_LU_CONN").filter(|&share| share != 0.0) {
            self.timing
                .as_mut()
                .expect("EISENJOCH_LU_CONN needs a timing term. Set a timing weight, or unset it.")
                .weighting = TimingWeighting::per_connection(share);
        }
        if let Some(v) = crate::env::var("EISENJOCH_LU_CRIT_EXP") {
            match self.timing.as_mut().map(|term| &mut term.weighting) {
                Some(TimingWeighting::PerNet { exponent, .. }) => *exponent = v,
                _ => panic!(
                    "EISENJOCH_LU_CRIT_EXP needs a timing term that weighs per net. Set a timing weight and unset EISENJOCH_LU_CONN, or unset it."
                ),
            }
        }
    }
}
