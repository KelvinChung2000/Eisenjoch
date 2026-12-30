use crate::placer::PlacerError;

/// Which LUT BELs count as land capacity. `SixOnly` matches the pin_access
/// legaliser, which leaves A5-D5 empty on the xc7 benchmarks.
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

/// Updates the timing of the first zone level from the expected cell positions after every `every` beta steps.
/// The estimate is then [`CriticalityEstimate::ZonePlaced`], the criticality exponent starts at
/// `first_exponent`, and each update moves the connection weights half way to the new ones.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimingUpdate {
    pub every: usize,
    pub first_exponent: f64,
}

impl TimingUpdate {
    /// Where VPR starts its criticality exponent.
    pub const VPR_FIRST_EXPONENT: f64 = 1.0;

    /// Panics unless `every` is positive and `first_exponent` is finite and positive.
    pub fn new(every: usize, first_exponent: f64) -> Self {
        assert!(
            every > 0,
            "the timing update needs at least one beta step between two runs, got 0"
        );
        assert!(
            first_exponent.is_finite() && first_exponent > 0.0,
            "the first criticality exponent must be finite and positive, got {first_exponent}"
        );
        Self {
            every,
            first_exponent,
        }
    }
}

/// Groups lone flip-flops of one control set into slices when the first zone level is short of slices.
/// Slices then carry a price of at most `price_cap` times the level's median gradient spread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SliceGrouping {
    pub price_cap: f64,
}

impl SliceGrouping {
    /// Panics unless `price_cap` is finite and not negative.
    pub fn new(price_cap: f64) -> Self {
        assert!(
            price_cap.is_finite() && price_cap >= 0.0,
            "the slice price cap must be finite and not negative, got {price_cap}"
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
    pub legalization: String,
    pub zone_w: usize,
    pub zone_h: usize,
    /// Side of the finest zone level; its argmax zone centroids go to the legaliser.
    pub finest_zone: usize,
    pub cost_x: f64,
    pub cost_y: f64,
    pub lut_sites: LutSites,
    pub num_threads: usize,
    pub clique_max_pins: usize,
    pub support_radius: usize,
    pub init_noise: f64,
    pub anneal: AnnealCfg,
    pub sinkhorn: SinkhornCfg,
    pub slice_grouping: Option<SliceGrouping>,
    pub timing: Option<TimingTerm>,
    pub timing_update: Option<TimingUpdate>,
}

impl Default for LandUseCfg {
    fn default() -> Self {
        Self {
            seed: 1,
            legalization: "pin_access".into(),
            zone_w: 16,
            zone_h: 16,
            finest_zone: 2,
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
                inner_max: 8,
                inner_tolerance: 0.01,
                line_search_from: None,
            },
            sinkhorn: SinkhornCfg {
                max_sweeps: 5000,
                tolerance: 1e-2,
            },
            slice_grouping: None,
            timing: None,
            timing_update: None,
        }
    }
}

impl LandUseCfg {
    /// The timing term with the estimate that `timing_update` asks for; fails when the two do not fit.
    pub(super) fn timing_term(&self) -> Result<Option<TimingTerm>, PlacerError> {
        let unfit = |why: &str| Err(PlacerError::PlacementFailed(format!("land_use {why}")));
        match (self.timing_update, self.timing) {
            (None, term) => Ok(term),
            (Some(_), None) => {
                unfit("the timing update has no timing term. Set a timing weight, or unset `timing_update`.")
            }
            (Some(_), Some(term)) => match term.weighting {
                TimingWeighting::PerNet { .. } => unfit(
                    "the timing update cannot weigh timing per net. Set `TimingWeighting::per_connection` or EISENJOCH_LU_CONN, or unset `timing_update`.",
                ),
                TimingWeighting::PerConnection { .. } => Ok(Some(TimingTerm {
                    estimate: CriticalityEstimate::ZonePlaced,
                    ..term
                })),
            },
        }
    }

    /// Each `EISENJOCH_LU_*` variable overrides the field it is assigned to. `EISENJOCH_LU_ZONE` sets
    /// both sides of the first zone level, and `EISENJOCH_LU_LINE` counts zone levels from 1, with 0
    /// for no line search. `EISENJOCH_LU_CONN` above 0 weighs timing per connection with that share.
    /// `EISENJOCH_LU_TIMING_UPDATE` is the number of beta steps between timing updates, with 0 for none.
    /// A variable whose term is off panics.
    pub fn apply_env_overrides(&mut self) {
        if let Some(v) = crate::env::var("EISENJOCH_LU_INNER") {
            self.anneal.inner_max = v;
        }
        if let Some(v) = crate::env::var("EISENJOCH_LU_STEP") {
            self.anneal.step = v;
        }
        if let Some(v) = crate::env::var::<usize>("EISENJOCH_LU_LINE") {
            self.anneal.line_search_from = v.checked_sub(1);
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
        if let Some(v) = crate::env::var("EISENJOCH_LU_ZONE") {
            (self.zone_w, self.zone_h) = (v, v);
        }
        if let Some(v) = crate::env::var("EISENJOCH_LU_FINEST") {
            self.finest_zone = v;
        }
        if let Some(v) = crate::env::var("EISENJOCH_LU_GROUP") {
            self.slice_grouping = Some(SliceGrouping::new(v));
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
        if let Some(every) = crate::env::var::<usize>("EISENJOCH_LU_TIMING_UPDATE") {
            self.timing_update =
                (every > 0).then(|| TimingUpdate::new(every, TimingUpdate::VPR_FIRST_EXPONENT));
        }
        if let Some(first_exponent) = crate::env::var("EISENJOCH_LU_TIMING_UPDATE_EXP") {
            let timing_update = self.timing_update.as_mut().expect(
                "EISENJOCH_LU_TIMING_UPDATE_EXP needs the timing update. Set EISENJOCH_LU_TIMING_UPDATE above 0, or unset it.",
            );
            *timing_update = TimingUpdate::new(timing_update.every, first_exponent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::without_timing_update(None, CriticalityEstimate::Ideal)]
    #[case::with_timing_update(Some(TimingUpdate::new(5, 8.0)), CriticalityEstimate::ZonePlaced)]
    fn a_timing_update_places_the_estimate(
        #[case] timing_update: Option<TimingUpdate>,
        #[case] estimate: CriticalityEstimate,
    ) {
        let cfg = LandUseCfg {
            timing: Some(TimingTerm {
                estimate: CriticalityEstimate::Ideal,
                weighting: TimingWeighting::per_connection(1.0),
            }),
            timing_update,
            ..LandUseCfg::default()
        };
        assert_eq!(cfg.timing_term().unwrap().unwrap().estimate, estimate);
    }

    #[rstest]
    #[case::no_timing_term(None, "Set a timing weight")]
    #[case::per_net(
        Some(TimingTerm::new(CriticalityEstimate::ZonePlaced, 10.0)),
        "EISENJOCH_LU_CONN"
    )]
    fn a_timing_update_rejects_a_term_it_cannot_weigh(
        #[case] timing: Option<TimingTerm>,
        #[case] way_out: &str,
    ) {
        let cfg = LandUseCfg {
            timing,
            timing_update: Some(TimingUpdate::new(5, 1.0)),
            ..LandUseCfg::default()
        };
        let error = cfg.timing_term().unwrap_err();
        assert!(error.to_string().contains(way_out), "{error}");
    }
}
