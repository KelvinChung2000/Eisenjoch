//! The exact line search between two assignments of the annealing.

use rayon::prelude::*;

use super::algorithm::{gradient, Assignment};
use super::config::LandUseCfg;
use super::interaction::Interaction;
use super::sinkhorn::Support;

/// Sums `term(0..entries)` in chunks of fixed size, so the thread count cannot change the rounding.
pub(super) fn ordered_sum(entries: usize, term: impl Fn(usize) -> f64 + Sync) -> f64 {
    const CHUNK: usize = 8192;
    let partial: Vec<f64> = (0..entries.div_ceil(CHUNK))
        .into_par_iter()
        .map(|c| (c * CHUNK..((c + 1) * CHUNK).min(entries)).map(&term).sum())
        .collect();
    partial.iter().sum()
}

/// The free energy `<P, A P D>/2 + <P, F> + <P, ln P>/beta` along `from + share * (to - from)`.
/// `slope` and `curvature` describe its quadratic part.
struct Chord<'a> {
    support: &'a Support,
    from: &'a [f64],
    to: &'a [f64],
    slope: f64,
    curvature: f64,
    beta: f64,
}

impl Chord<'_> {
    fn derivative(&self, share: f64) -> f64 {
        let mixing = ordered_sum(self.from.len(), |e| {
            let d = self.to[e] - self.from[e];
            if d == 0.0 {
                0.0
            } else {
                let log_p = (self.from[e] + share * d).max(f64::MIN_POSITIVE).ln();
                self.support.entry_mass(e) * d * log_p
            }
        });
        self.slope + share * self.curvature + mixing / self.beta
    }

    /// Exact line search of Evans' partial linearisation (Transportation Research 10, 1976).
    fn minimiser(&self, tolerance: f64) -> f64 {
        if self.derivative(1.0) <= 0.0 {
            return 1.0;
        }
        let (mut low, mut high) = (0.0, 1.0);
        while high - low > tolerance {
            let mid = f64::midpoint(low, high);
            if self.derivative(mid) <= 0.0 {
                low = mid;
            } else {
                high = mid;
            }
        }
        f64::midpoint(low, high)
    }
}

/// The gradient `g` of an assignment and its energy without the entropy term.
pub(super) struct Linearisation {
    pub g: Vec<f64>,
    pub energy: f64,
}

impl Linearisation {
    pub(super) fn at(asg: &Assignment, inter: &Interaction, cfg: &LandUseCfg) -> Self {
        let mut g = vec![0.0; asg.support.entries()];
        let energy = gradient(asg, inter, cfg.cost_x, cfg.cost_y, &mut g);
        Self { g, energy }
    }
}

/// Moves `asg` back along the chord from `from` to the least free energy.
/// Returns the share of the step kept and the linearisation there, which is exact as `G` is affine in `P`.
pub(super) fn line_search(
    asg: &mut Assignment,
    from: &[f64],
    here: &Linearisation,
    inter: &Interaction,
    cfg: &LandUseCfg,
    beta: f64,
) -> (f64, Linearisation) {
    let there = Linearisation::at(asg, inter, cfg);
    let step = |e: usize| asg.support.entry_mass(e) * (asg.p[e] - from[e]);
    let chord = Chord {
        support: &asg.support,
        from,
        to: &asg.p,
        slope: ordered_sum(from.len(), |e| here.g[e] * step(e)),
        curvature: ordered_sum(from.len(), |e| (there.g[e] - here.g[e]) * step(e)),
        beta,
    };
    let share = chord.minimiser(cfg.anneal.inner_tolerance);
    let energy = here.energy + share * chord.slope + 0.5 * share * share * chord.curvature;
    let blend = |a: &[f64], b: &[f64]| -> Vec<f64> {
        a.par_iter()
            .zip(b)
            .map(|(&a, &b)| a + share * (b - a))
            .collect()
    };
    let g = blend(&here.g, &there.g);
    asg.p = blend(from, &asg.p);
    (share, Linearisation { g, energy })
}

pub(super) fn log_line_search(depth: usize, shares: &[f64]) {
    if !shares.is_empty() {
        log::info!(
            "[land_use] L{depth} line search: mean share {:.3}, least {:.3} over {} updates",
            shares.iter().sum::<f64>() / shares.len() as f64,
            shares.iter().copied().fold(f64::INFINITY, f64::min),
            shares.len()
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::zones::{Footprint, RowDemand, ZoneLoads};
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::downhill_all_the_way(-3.0, 2.0, 1.0)]
    #[case::least_energy_inside(-1.0, 4.0, 0.25)]
    fn line_search_stops_at_the_least_free_energy(
        #[case] slope: f64,
        #[case] curvature: f64,
        #[case] share: f64,
    ) {
        let mut demand = RowDemand::default();
        demand.push(Footprint::default());
        let loads = ZoneLoads::new(1, 2, |_, _| Vec::new());
        let support = Support::new(&[vec![0, 1]], &demand, &loads, 2).unwrap();
        let chord = Chord {
            support: &support,
            from: &[0.7, 0.3],
            to: &[0.3, 0.7],
            slope,
            curvature,
            beta: f64::INFINITY,
        };
        assert!((chord.minimiser(1e-6) - share).abs() < 1e-6);
    }
}
