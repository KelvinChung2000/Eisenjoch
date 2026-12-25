//! BPR pipe cost: `R_eff = base * (1 + alpha * (usage / eff_capacity)^beta)` with
//! `eff_capacity = capacity * borrow_slack(span)`. A wire counts only at its
//! max-reach span, so short-span pipes get extra capacity to model borrowing
//! longer wires.

use super::network::{Pipe, PipeNetwork};

/// Max span (composite units) at which borrowing a longer wire is credible;
/// xc7 hex wires reach 6.
const SHORT_SPAN_BORROW_LIMIT: i32 = 6;

/// Capacity inflation per span step below the limit: span 1 → +25 %, span ≥ 6 → 0.
const BORROW_SLACK_PER_STEP: f64 = 0.05;

pub(super) fn borrow_slack(span: i32) -> f64 {
    if span >= SHORT_SPAN_BORROW_LIMIT {
        1.0
    } else {
        1.0 + BORROW_SLACK_PER_STEP * f64::from(SHORT_SPAN_BORROW_LIMIT - span)
    }
}

/// Shared by the BPR term and the hardening update so both measure overflow
/// against the same denominator.
pub(super) fn effective_capacity(pipe: &Pipe) -> f64 {
    pipe.capacity * borrow_slack(pipe.span())
}

#[derive(Clone, Copy, Debug)]
pub struct ResistanceModel {
    /// `0` disables congestion pushback.
    pub alpha: f64,
    /// Higher sharpens the congestion knee.
    pub beta: f64,
    /// Upper bound on the BPR multiplier. Bounding the tail, unlike reshaping
    /// alpha or beta, stops the congestion term from swamping wirelength.
    pub cap: f64,
}

impl Default for ResistanceModel {
    fn default() -> Self {
        Self {
            alpha: 0.05,
            beta: 4.0,
            cap: f64::INFINITY,
        }
    }
}

impl ResistanceModel {
    fn multiplier(&self, ratio: f64) -> f64 {
        (1.0 + self.alpha * ratio.powf(self.beta)).min(self.cap)
    }

    pub(super) fn effective_resistance(&self, pipe: &Pipe) -> f64 {
        if pipe.capacity <= 0.0 {
            return pipe.base_resistance;
        }
        let ratio = pipe.net_count.max(0.0) / effective_capacity(pipe);
        pipe.base_resistance * self.multiplier(ratio)
    }

    /// `Φ = Σ_pipe ∫₀^u t(w) dw = Σ base·(u + α·u^(β+1) / ((β+1)·c_eff^β))`, whose
    /// stationary point is the user equilibrium. Monitor-only: unlike the
    /// placer's `Σ demand·label` energy, this is the scalar that should descend.
    pub(super) fn beckmann_potential(&self, network: &PipeNetwork) -> f64 {
        let Self { alpha, beta, .. } = *self;
        let mut total = 0.0f64;
        for pipe in network.pipes.iter().filter(|pipe| pipe.net_count > 0.0) {
            let u = pipe.net_count;
            let eff_cap = effective_capacity(pipe);
            let congested = if eff_cap > 0.0 {
                alpha * u.powf(beta + 1.0) / ((beta + 1.0) * eff_cap.powf(beta))
            } else {
                0.0
            };
            total += pipe.base_resistance * (u + congested);
        }
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    /// `ratio` is the usage over the slack-inflated capacity, so 1.25x overload on
    /// a span-1 pipe costs what a long pipe costs at its nominal capacity.
    #[rstest]
    #[case::unused(6, 10.0, 0.0, 0.0)]
    #[case::half_capacity(6, 10.0, 5.0, 0.5)]
    #[case::long_span_at_capacity(6, 10.0, 10.0, 1.0)]
    #[case::overload(6, 10.0, 20.0, 2.0)]
    #[case::overload_is_unbounded(6, 1.0, 100.0, 100.0)]
    #[case::zero_capacity(6, 0.0, 5.0, 0.0)]
    #[case::short_span_at_nominal_capacity(1, 10.0, 10.0, 0.8)]
    #[case::short_span_overflow(1, 10.0, 12.5, 1.0)]
    fn resistance_follows_bpr(
        #[case] span: i32,
        #[case] capacity: f64,
        #[case] net_count: f64,
        #[case] ratio: f64,
    ) {
        let mut pipe = Pipe::between(0, span as usize, 64, 1.0, capacity);
        pipe.net_count = net_count;
        let got = ResistanceModel::default().effective_resistance(&pipe);
        let expected = 1.0 + 0.05 * ratio.powi(4);
        assert!(
            (got - expected).abs() < 1e-12 * expected,
            "got {got}, expected {expected}"
        );
    }

    #[rstest]
    #[case(1, 1.25)]
    #[case(2, 1.20)]
    #[case(3, 1.15)]
    #[case(4, 1.10)]
    #[case(5, 1.05)]
    #[case(6, 1.0)]
    #[case(18, 1.0)]
    fn borrow_slack_follows_span_schedule(#[case] span: i32, #[case] slack: f64) {
        assert!((borrow_slack(span) - slack).abs() < 1e-12);
    }

    /// The cap binds only above the knee, never raises a price and never drops
    /// a pipe below its base resistance.
    #[rstest]
    #[case(0.0, 1.0)]
    #[case(0.5, 1.0 + 0.05 * 0.0625)]
    #[case(1.0, 1.05)]
    #[case(57.0, 10.0)]
    #[case(247.0, 10.0)]
    fn cap_bounds_the_multiplier(#[case] ratio: f64, #[case] expected: f64) {
        let uncapped = ResistanceModel::default();
        let capped = ResistanceModel {
            cap: 10.0,
            ..uncapped
        };
        assert!((capped.multiplier(ratio) - expected).abs() < 1e-9);
        assert!(capped.multiplier(ratio) <= uncapped.multiplier(ratio));
        let curve = 1.0 + 0.05 * ratio.powi(4);
        assert!((uncapped.multiplier(ratio) - curve).abs() < 1e-9 * curve);
    }
}
