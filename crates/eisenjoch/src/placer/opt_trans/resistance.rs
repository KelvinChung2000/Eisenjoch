//! BPR pipe cost: `R_eff = base * (1 + alpha * (usage / eff_capacity)^beta)` with
//! `eff_capacity = capacity * borrow_slack(span)`. A wire counts only at its
//! max-reach span, so short-span pipes get extra capacity to model borrowing
//! longer wires.

use super::network::{Pipe, PipeType};
use std::sync::OnceLock;

pub(crate) const BPR_ALPHA_DEFAULT: f64 = 0.05;
pub(crate) const BPR_BETA_DEFAULT: f64 = 4.0;

/// BPR alpha, overridable via `EISENJOCH_OT_BPR_ALPHA` (`0` disables congestion pushback).
#[inline]
pub(crate) fn bpr_alpha() -> f64 {
    static ALPHA: OnceLock<f64> = OnceLock::new();
    *ALPHA.get_or_init(|| {
        crate::env::var::<f64>("EISENJOCH_OT_BPR_ALPHA")
            .map(|v| v.max(0.0))
            .unwrap_or(BPR_ALPHA_DEFAULT)
    })
}

/// BPR beta, overridable via `EISENJOCH_OT_BPR_BETA`; higher sharpens the congestion knee.
#[inline]
pub(crate) fn bpr_beta() -> f64 {
    static BETA: OnceLock<f64> = OnceLock::new();
    *BETA.get_or_init(|| {
        crate::env::var::<f64>("EISENJOCH_OT_BPR_BETA")
            .map(|v| v.max(1.0))
            .unwrap_or(BPR_BETA_DEFAULT)
    })
}

/// Upper bound on the BPR multiplier from `EISENJOCH_OT_BPR_CAP`; unset is
/// unbounded. Bounding the tail, unlike reshaping alpha or beta, stops the
/// congestion term from swamping wirelength.
#[inline]
pub(crate) fn bpr_cap() -> f64 {
    static CAP: OnceLock<f64> = OnceLock::new();
    *CAP.get_or_init(|| {
        crate::env::var::<f64>("EISENJOCH_OT_BPR_CAP")
            .map(|v| v.max(1.0))
            .unwrap_or(f64::INFINITY)
    })
}

#[cfg(test)]
pub(crate) const BPR_ALPHA: f64 = BPR_ALPHA_DEFAULT;
#[cfg(test)]
pub(crate) const BPR_BETA: f64 = BPR_BETA_DEFAULT;

/// Max span (composite units) at which borrowing a longer wire is credible;
/// xc7 hex wires reach 6.
pub(crate) const SHORT_SPAN_BORROW_LIMIT: i32 = 6;

/// Capacity inflation per span step below the limit: span 1 → +25 %, span ≥ 6 → 0.
pub(crate) const BORROW_SLACK_PER_STEP: f64 = 0.05;

#[inline(always)]
fn pipe_span(pipe_type: &PipeType) -> i32 {
    match pipe_type {
        PipeType::InterTile(_) => 1,
        PipeType::LongRange { dx, dy } => dx.abs() + dy.abs(),
    }
}

#[inline(always)]
pub(crate) fn borrow_slack(span: i32) -> f64 {
    if span >= SHORT_SPAN_BORROW_LIMIT {
        1.0
    } else {
        1.0 + BORROW_SLACK_PER_STEP * (SHORT_SPAN_BORROW_LIMIT - span) as f64
    }
}

/// Shared by the BPR term and the hardening update so both measure overflow
/// against the same denominator.
#[inline(always)]
pub(crate) fn effective_capacity(pipe: &Pipe) -> f64 {
    pipe.capacity * borrow_slack(pipe_span(&pipe.pipe_type))
}

/// `min(1 + alpha * ratio^beta, cap)`, kept apart from the env readers so the cap is testable.
#[inline(always)]
pub(crate) fn bpr_multiplier(alpha: f64, ratio: f64, beta: f64, cap: f64) -> f64 {
    (1.0 + alpha * ratio.powf(beta)).min(cap)
}

#[derive(Clone, Copy, Default)]
pub struct ResistanceModel;

impl ResistanceModel {
    #[inline(always)]
    pub fn effective_resistance(&self, pipe: &Pipe) -> f64 {
        let base = pipe.base_resistance;
        let cap = pipe.capacity;
        if cap <= 0.0 {
            return base;
        }
        let eff_cap = effective_capacity(pipe);
        let usage = pipe.net_count.max(0.0);
        let ratio = usage / eff_cap;
        base * bpr_multiplier(bpr_alpha(), ratio, bpr_beta(), bpr_cap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::placer::opt_trans::network::{Direction, PipeType};

    fn pipe_with_span(dx: i32, dy: i32, capacity: f64, net_count: f64) -> Pipe {
        let pipe_type = if dx.abs() + dy.abs() <= 1 {
            PipeType::InterTile(Direction::East)
        } else {
            PipeType::LongRange { dx, dy }
        };
        Pipe {
            from: 0,
            to: 1,
            base_resistance: 1.0,
            capacity,
            net_count,
            eff_conductance: 1.0,
            pipe_type,
        }
    }

    /// Pipe with no borrowing slack (span >= SHORT_SPAN_BORROW_LIMIT).
    fn long_pipe(capacity: f64, net_count: f64) -> Pipe {
        pipe_with_span(0, SHORT_SPAN_BORROW_LIMIT, capacity, net_count)
    }

    #[test]
    fn zero_usage_returns_base_resistance() {
        let model = ResistanceModel;
        let r = model.effective_resistance(&long_pipe(10.0, 0.0));
        assert!((r - 1.0).abs() < 1e-12);
    }

    #[test]
    fn half_capacity_is_mild() {
        let model = ResistanceModel;
        let r = model.effective_resistance(&long_pipe(10.0, 5.0));
        let expected = 1.0 * (1.0 + BPR_ALPHA * 0.5f64.powf(BPR_BETA));
        assert!((r - expected).abs() < 1e-12);
    }

    #[test]
    fn full_capacity_is_alpha_over_base() {
        let model = ResistanceModel;
        let r = model.effective_resistance(&long_pipe(10.0, 10.0));
        assert!((r - (1.0 + BPR_ALPHA)).abs() < 1e-12);
    }

    #[test]
    fn overload_grows_polynomially() {
        let model = ResistanceModel;
        let r = model.effective_resistance(&long_pipe(10.0, 20.0));
        let expected = 1.0 * (1.0 + BPR_ALPHA * 2.0f64.powf(BPR_BETA));
        assert!((r - expected).abs() < 1e-12);
    }

    #[test]
    fn overload_grows_unbounded() {
        let model = ResistanceModel;
        let r = model.effective_resistance(&long_pipe(1.0, 100.0));
        let expected = 1.0 * (1.0 + BPR_ALPHA * 100.0f64.powf(BPR_BETA));
        assert!((r - expected).abs() < 1e-6);
    }

    #[test]
    fn zero_capacity_returns_base() {
        let model = ResistanceModel;
        let r = model.effective_resistance(&long_pipe(0.0, 5.0));
        assert!((r - 1.0).abs() < 1e-12);
    }

    #[test]
    fn borrow_slack_follows_span_schedule() {
        // span=1 → +25%, span=2 → +20%, …, span=5 → +5%, span>=6 → 0.
        assert!((borrow_slack(1) - 1.25).abs() < 1e-12);
        assert!((borrow_slack(2) - 1.20).abs() < 1e-12);
        assert!((borrow_slack(3) - 1.15).abs() < 1e-12);
        assert!((borrow_slack(4) - 1.10).abs() < 1e-12);
        assert!((borrow_slack(5) - 1.05).abs() < 1e-12);
        assert!((borrow_slack(6) - 1.0).abs() < 1e-12);
        assert!((borrow_slack(18) - 1.0).abs() < 1e-12);
    }

    #[test]
    fn short_span_at_nominal_capacity_has_no_penalty_with_slack() {
        // Span-1 pipe at usage=capacity. Without slack: R = base * (1 + alpha).
        // With slack=1.25: ratio=1/1.25=0.8, R = base * (1 + alpha * 0.8^4).
        let model = ResistanceModel;
        let r = model.effective_resistance(&pipe_with_span(1, 0, 10.0, 10.0));
        let expected = 1.0 + BPR_ALPHA * (1.0 / 1.25f64).powf(BPR_BETA);
        assert!(
            (r - expected).abs() < 1e-12,
            "got {}, expected {}",
            r,
            expected
        );
        assert!(r < 1.0 + BPR_ALPHA);
    }

    #[test]
    fn mild_short_span_overflow_scales_gently() {
        // span-1 pipe at 25% overflow (usage=1.25*cap). Effective ratio is
        // exactly 1.0, so R = base * (1 + alpha) — the same penalty a long
        // pipe gets at its nominal capacity.
        let model = ResistanceModel;
        let r = model.effective_resistance(&pipe_with_span(1, 0, 10.0, 12.5));
        let expected = 1.0 + BPR_ALPHA;
        assert!((r - expected).abs() < 1e-12);
    }

    #[test]
    fn long_span_gets_no_slack() {
        // span-6 pipe has no slack: plain BPR at usage=capacity.
        let model = ResistanceModel;
        let r = model.effective_resistance(&pipe_with_span(0, 6, 10.0, 10.0));
        assert!((r - (1.0 + BPR_ALPHA)).abs() < 1e-12);
    }

    /// `(ratio, cap, expected)` at alpha=0.05 / beta=4: uncapped cases pin the
    /// curve, capped ones pin the bound.
    #[test]
    fn bpr_multiplier_saturates_at_cap() {
        let cases: [(f64, f64, f64); 6] = [
            // Below the knee the cap is inactive.
            (0.5, f64::INFINITY, 1.0 + 0.05 * 0.5f64.powi(4)),
            (0.5, 10.0, 1.0 + 0.05 * 0.5f64.powi(4)),
            // At capacity, still far under any sane cap.
            (1.0, 10.0, 1.05),
            // Heavy oversubscription: uncapped explodes, capped binds.
            (57.0, f64::INFINITY, 1.0 + 0.05 * 57f64.powi(4)),
            (57.0, 10.0, 10.0),
            (247.0, 10.0, 10.0),
        ];
        for (ratio, cap, expected) in cases {
            let got = bpr_multiplier(0.05, ratio, 4.0, cap);
            assert!(
                (got - expected).abs() < 1e-9 * expected.max(1.0),
                "ratio={ratio} cap={cap}: got {got}, want {expected}"
            );
        }
    }

    /// A cap must never raise a price, and must never fall below 1.0 (a pipe
    /// can cost its base resistance, never less).
    #[test]
    fn bpr_cap_only_ever_lowers_the_multiplier() {
        for ratio in [0.0, 0.25, 1.0, 4.0, 57.0, 247.0] {
            let uncapped = bpr_multiplier(0.05, ratio, 4.0, f64::INFINITY);
            let capped = bpr_multiplier(0.05, ratio, 4.0, 10.0);
            assert!(capped <= uncapped, "ratio={ratio}: cap raised the price");
            assert!(capped >= 1.0, "ratio={ratio}: capped below base");
        }
    }
}
