use std::collections::BTreeMap;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::common::{DelayT, IdString};
use crate::context::{BelPin, Context};
use crate::netlist::{CellId, NetId};
use crate::placer::PlacerError;
use crate::sta::{
    CritNorm, DelayBounds, InterconnectModel, NetSink, PlacedEstimate, StaSession,
    NOTIONAL_CLASSLESS_PIPS,
};

use super::config::{CriticalityEstimate, TimingTerm, TimingUpdate, TimingWeighting};

fn failed(msg: impl Into<String>) -> PlacerError {
    PlacerError::PlacementFailed(msg.into())
}

/// The criticality exponent of the finest zone level, where VPR's own ramp ends.
const FINEST_EXPONENT: f64 = 8.0;

/// Criticality exponent of zone level `depth`, linear in the zone side from `coarsest_exponent`.
fn ramped_exponent(sizes: &[(usize, usize)], depth: usize, coarsest_exponent: f64) -> f64 {
    let side = |level: usize| sizes[level].0 as f64;
    let (coarsest, finest) = (side(0), side(sizes.len() - 1));
    let shrunk = if coarsest > finest {
        (coarsest - side(depth)) / (coarsest - finest)
    } else {
        1.0
    };
    coarsest_exponent + (FINEST_EXPONENT - coarsest_exponent) * shrunk
}

/// One [`TimingWeighting`] evaluated at the current criticalities.
pub(super) enum TimingWeights {
    /// Multiplier of every trip of a net.
    PerNet(FxHashMap<NetId, f64>),
    /// Relative trips of each of [`Timing::sinks`], which sum to `share` times the wirelength trips.
    PerConnection { share: f64, urgency: Vec<f64> },
}

/// The largest offset along each axis, in tiles, at which the delay matrix holds a sampled delay.
const REACH: usize = 32;

#[derive(Clone, Copy, Debug)]
struct Sample {
    dx: usize,
    dy: usize,
    delay_ps: DelayT,
}

/// Median delay from one source pin by tile offset, as in VPR's delta delay placement model.
/// Beyond [`REACH`] it grows at the mean slope over the outer half of the samples.
#[derive(Clone, Debug)]
struct DeltaDelay {
    ps: Vec<[f64; REACH + 1]>,
    per_dx: f64,
    per_dy: f64,
}

impl DeltaDelay {
    /// An offset without a sample takes the interpolation between its sampled neighbours along x.
    fn from_samples(samples: &[Sample]) -> Result<Self, PlacerError> {
        let mut by_offset: Vec<BTreeMap<usize, Vec<DelayT>>> = vec![BTreeMap::new(); REACH + 1];
        for s in samples.iter().filter(|s| s.dy <= REACH) {
            by_offset[s.dy].entry(s.dx).or_default().push(s.delay_ps);
        }
        let mut ps = vec![[0.0; REACH + 1]; REACH + 1];
        for (dy, delays) in by_offset.into_iter().enumerate() {
            let medians: BTreeMap<usize, f64> = delays
                .into_iter()
                .map(|(dx, mut delays)| {
                    let middle = delays.len() / 2;
                    let (_, &mut median, _) = delays.select_nth_unstable(middle);
                    (dx, f64::from(median))
                })
                .collect();
            for (dx, at) in ps[dy].iter_mut().enumerate() {
                let before = medians.range(..=dx).next_back();
                let after = medians.range(dx..).next();
                let (Some((&near, &low)), Some((&far, &high))) = (before, after) else {
                    return Err(failed(format!(
                        "land_use timing: no pin samples the delay at the offset ({dx},{dy}) tiles or on both sides of it along x. Use the ideal timing criticality without `timing_update`."
                    )));
                };
                let share = (dx - near) as f64 / (far - near).max(1) as f64;
                *at = low + share * (high - low);
            }
        }
        let half = REACH / 2;
        let mean_slope = |rise: &dyn Fn(usize) -> f64| {
            (0..=REACH).map(rise).sum::<f64>() / ((REACH + 1) * (REACH - half)) as f64
        };
        Ok(Self {
            per_dx: mean_slope(&|dy| ps[dy][REACH] - ps[dy][half]),
            per_dy: mean_slope(&|dx| ps[REACH][dx] - ps[half][dx]),
            ps,
        })
    }

    fn at(&self, dx: f64, dy: f64) -> f64 {
        let split = |offset: f64| {
            let inside = offset.min(REACH as f64);
            let cell = (inside as usize).min(REACH - 1);
            (cell, inside - cell as f64, offset - inside)
        };
        let (x, share_x, beyond_x) = split(dx);
        let (y, share_y, beyond_y) = split(dy);
        let along_x = |row: &[f64; REACH + 1]| row[x] + share_x * (row[x + 1] - row[x]);
        let (low, high) = (along_x(&self.ps[y]), along_x(&self.ps[y + 1]));
        low + share_y * (high - low) + self.per_dx * beyond_x + self.per_dy * beyond_y
    }
}

/// Interconnect delay between two positions, from RustSTA pip delays between one source pin near the
/// die centre and the pins that the design uses on the BEL bucket with the most timed sinks.
#[derive(Clone, Debug)]
struct ZoneDelay {
    early: DeltaDelay,
    late: DeltaDelay,
}

impl ZoneDelay {
    fn calibrate(
        ctx: &Context,
        model: &InterconnectModel,
        sinks: &[TimedSink],
    ) -> Result<Self, PlacerError> {
        let bucket_port = |pin: crate::netlist::CellPin| {
            (
                ctx.resolve_bucket(ctx.design.cell(pin.cell).cell_type),
                pin.port,
            )
        };
        let mut drivers: FxHashMap<_, usize> = FxHashMap::default();
        let mut sink_ports: FxHashMap<IdString, FxHashSet<IdString>> = FxHashMap::default();
        let mut sink_buckets: FxHashMap<IdString, usize> = FxHashMap::default();
        for s in sinks {
            let net = ctx.design.net(s.sink.net);
            let driver = net.driver().expect("a timed sink has a driver");
            *drivers.entry(bucket_port(driver)).or_default() += 1;
            let (bucket, port) = bucket_port(net.users()[s.sink.user as usize]);
            sink_ports.entry(bucket).or_default().insert(port);
            *sink_buckets.entry(bucket).or_default() += 1;
        }
        let (&(source_bucket, source_port), _) = drivers
            .iter()
            .max_by_key(|&(&(b, p), &n)| (n, ctx.name_of(b), ctx.name_of(p)))
            .ok_or_else(|| failed("land_use timing: the design has no timed sink"))?;
        let (&sink_bucket, _) = sink_buckets
            .iter()
            .max_by_key(|&(&b, &n)| (n, ctx.name_of(b)))
            .expect("a design with a timed driver has a timed sink");
        let centre = (ctx.grid_dim_x() / 2, ctx.grid_dim_y() / 2);
        let wire_of = |bel, port| ctx.bel_pin_wire(BelPin::new(bel, port)).map(|w| w.id());
        let source_bel = ctx
            .bucket_bel_list(source_bucket)
            .iter()
            .copied()
            .filter(|&bel| wire_of(bel, source_port).is_some())
            .min_by_key(|&bel| {
                let loc = ctx.bel(bel).loc();
                (
                    (loc.x - centre.0).abs() + (loc.y - centre.1).abs(),
                    loc.x,
                    loc.y,
                    loc.z,
                )
            })
            .ok_or_else(|| {
                failed(format!(
                    "land_use timing: no {} BEL has a wire for pin {}",
                    ctx.name_of(source_bucket),
                    ctx.name_of(source_port)
                ))
            })?;
        let source = wire_of(source_bel, source_port).expect("filtered on a pin wire");
        let origin = ctx.bel(source_bel).loc();
        let reached = model.exact_delays_from(ctx.chipdb(), source);
        let mut early = Vec::new();
        let mut late = Vec::new();
        let mut unreached = 0usize;
        for &port in &sink_ports[&sink_bucket] {
            for &bel in ctx.bucket_bel_list(sink_bucket).iter() {
                let Some(wire) = wire_of(bel, port) else {
                    continue;
                };
                let Some(delay) = reached.get(&wire) else {
                    unreached += 1;
                    continue;
                };
                let loc = ctx.bel(bel).loc();
                let sample = |delay_ps| Sample {
                    dx: loc.x.abs_diff(origin.x) as usize,
                    dy: loc.y.abs_diff(origin.y) as usize,
                    delay_ps,
                };
                early.push(sample(delay.early_ps));
                late.push(sample(delay.late_ps));
            }
        }
        let delay = Self {
            early: DeltaDelay::from_samples(&early)?,
            late: DeltaDelay::from_samples(&late)?,
        };
        let far = REACH as f64;
        eprintln!(
            "[land_use] zone delay from {}.{} at ({},{}) to {}: {} samples, {unreached} unreached, late {:.0} ps at offset 0, {:.0} at ({REACH},0), {:.0} at (0,{REACH}), then {:.1} per x tile and {:.1} per y tile",
            ctx.name_of(source_bucket),
            ctx.name_of(source_port),
            origin.x,
            origin.y,
            ctx.name_of(sink_bucket),
            late.len(),
            delay.late.at(0.0, 0.0),
            delay.late.at(far, 0.0),
            delay.late.at(0.0, far),
            delay.late.per_dx,
            delay.late.per_dy,
        );
        Ok(delay)
    }

    fn between(&self, a: (f64, f64), b: (f64, f64)) -> DelayBounds {
        let (dx, dy) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
        let ps = |delay: &DeltaDelay| delay.at(dx, dy).round().max(0.0) as DelayT;
        DelayBounds {
            early_ps: ps(&self.early),
            late_ps: ps(&self.late),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct TimedSink {
    pub sink: NetSink,
    pub driver: CellId,
    pub user: CellId,
}

/// RustSTA session whose net criticalities scale the interaction weights.
pub(super) struct Timing {
    pub term: TimingTerm,
    pub sinks: Vec<TimedSink>,
    coarsest_exponent: f64,
    session: StaSession,
    zone_delay: Option<ZoneDelay>,
}

impl Timing {
    /// Times the design with zero interconnect delay; fails when no clock constrains any sink.
    pub fn ideal(
        ctx: &Context,
        term: TimingTerm,
        timing_update: Option<TimingUpdate>,
    ) -> Result<Self, PlacerError> {
        let sta = |e: crate::sta::StaSessionError| failed(format!("land_use timing: {e}"));
        let model =
            InterconnectModel::new(ctx, NOTIONAL_CLASSLESS_PIPS, PlacedEstimate::ExactSearch)
                .map_err(|e| sta(e.into()))?;
        let mut sinks = Vec::new();
        let zone_delay_model = model.clone();
        let session = StaSession::build_ideal(ctx, model).map_err(sta)?;
        for (net, info) in ctx.design.iter_alive_nets() {
            let Some(driver) = info.driver() else {
                continue;
            };
            for user in session.timed_users(net).map_err(sta)? {
                sinks.push(TimedSink {
                    sink: NetSink { net, user },
                    driver: driver.cell,
                    user: info.users()[user as usize].cell,
                });
            }
        }
        let zone_delay = match term.estimate {
            CriticalityEstimate::Ideal => None,
            CriticalityEstimate::ZonePlaced => {
                Some(ZoneDelay::calibrate(ctx, &zone_delay_model, &sinks)?)
            }
        };
        Ok(Self {
            term,
            sinks,
            coarsest_exponent: timing_update.map_or(TimingUpdate::VPR_FIRST_EXPONENT, |update| {
                update.first_exponent
            }),
            session,
            zone_delay,
        })
    }

    /// Whether the interaction weights differ between zone levels.
    pub fn changes_with_level(&self) -> bool {
        self.term.estimate == CriticalityEstimate::ZonePlaced
            || matches!(self.term.weighting, TimingWeighting::PerConnection { .. })
    }

    /// Weights at zone level `depth` from the WNS-relaxed sink criticalities; a net takes its largest one.
    pub fn weights(
        &self,
        ctx: &Context,
        sizes: &[(usize, usize)],
        depth: usize,
    ) -> Result<TimingWeights, PlacerError> {
        let sta = |e: crate::sta::StaSessionError| failed(format!("land_use timing: {e}"));
        let mut crit: FxHashMap<NetId, f64> = ctx
            .design
            .iter_alive_nets()
            .map(|(net, _)| (net, 0.0))
            .collect();
        let mut sink_crit: Vec<Option<f64>> = Vec::with_capacity(self.sinks.len());
        for s in &self.sinks {
            let c = self
                .session
                .normalised_criticality(s.sink, CritNorm::WnsRelaxed)
                .map_err(sta)?;
            sink_crit.push(c);
            if let Some(c) = c {
                let net = crit
                    .get_mut(&s.sink.net)
                    .expect("every alive net has an entry");
                *net = net.max(c);
            }
        }
        let timed = sink_crit.iter().flatten().count();
        if timed == 0 {
            return Err(failed(format!(
                "land_use timing: none of {} timed sinks has a setup criticality; constrain a clock with add_clock, constrain_clocks or apply_sdc",
                self.sinks.len()
            )));
        }
        let above_half = crit.values().filter(|&&c| c > 0.5).count();
        eprintln!(
            "[land_use] timing: {timed}/{} sinks timed, {above_half} nets with crit > 0.5, WNS {:.3} ns",
            self.sinks.len(),
            self.wns_ns()
        );
        Ok(match self.term.weighting {
            TimingWeighting::PerNet { weight, exponent } => TimingWeights::PerNet(
                crit.into_iter()
                    .map(|(net, c)| (net, 1.0 + weight * c.powf(exponent)))
                    .collect(),
            ),
            TimingWeighting::PerConnection { share } => {
                let exponent = ramped_exponent(sizes, depth, self.coarsest_exponent);
                TimingWeights::PerConnection {
                    share,
                    urgency: sink_crit
                        .into_iter()
                        .map(|c| c.map_or(0.0, |c| c.powf(exponent)))
                        .collect(),
                }
            }
        })
    }

    pub fn wns_ns(&self) -> f64 {
        self.session
            .pair_budgets()
            .iter()
            .map(|b| b.wns_ns)
            .fold(f64::INFINITY, f64::min)
    }

    /// Updates the timing with the delays between cell positions; `position` maps a cell to its tile coordinates.
    pub fn refresh(
        &mut self,
        same_row: impl Fn(CellId, CellId) -> bool,
        position: impl Fn(CellId) -> Result<(f64, f64), PlacerError>,
    ) -> Result<(), PlacerError> {
        let zone_delay = self
            .zone_delay
            .as_ref()
            .expect("only the zone-placed estimate refreshes");
        let delays = self
            .sinks
            .iter()
            .map(|s| {
                let delay = match same_row(s.driver, s.user) {
                    true => DelayBounds::ZERO,
                    false => zone_delay.between(position(s.driver)?, position(s.user)?),
                };
                Ok((s.sink, delay))
            })
            .collect::<Result<Vec<_>, PlacerError>>()?;
        self.session
            .set_connection_delays(&delays)
            .map_err(|e| failed(format!("land_use timing: {e}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case::coarsest(0, 1.0, 1.0)]
    #[case::second(1, 1.0, 5.0)]
    #[case::third(2, 1.0, 7.0)]
    #[case::finest(3, 1.0, 8.0)]
    #[case::coarsest_given(0, 4.5, 4.5)]
    #[case::second_given(1, 4.5, 6.5)]
    #[case::finest_given(3, 4.5, 8.0)]
    #[case::level_from_the_finest_exponent(1, 8.0, 8.0)]
    fn exponent_ramps_with_the_zone_side(
        #[case] depth: usize,
        #[case] coarsest: f64,
        #[case] exponent: f64,
    ) {
        let sizes = [(16, 16), (8, 8), (4, 4), (2, 2)];
        assert_eq!(ramped_exponent(&sizes, depth, coarsest), exponent);
    }

    /// Delays of `100 + 10 dx + 7 dy` up to 16 tiles and twice that growth beyond, without the given columns.
    fn samples(missing: &[usize]) -> Vec<Sample> {
        let growth = |d: usize| (d + d.saturating_sub(16)) as DelayT;
        (0..=REACH + 2)
            .filter(|dx| !missing.contains(dx))
            .flat_map(|dx| (0..=REACH).map(move |dy| (dx, dy)))
            .flat_map(|(dx, dy)| {
                let delay_ps = 100 + 10 * growth(dx) + 7 * growth(dy);
                [delay_ps - 90, delay_ps, delay_ps + 1].map(|delay_ps| Sample { dx, dy, delay_ps })
            })
            .collect()
    }

    #[rstest]
    #[case::at_a_sample(3.0, 4.0, 158.0)]
    #[case::between_samples(2.5, 4.25, 154.75)]
    #[case::in_a_missing_column(5.0, 0.0, 150.0)]
    #[case::beside_a_missing_column(5.5, 2.0, 169.0)]
    #[case::last_column_missing(32.0, 0.0, 580.0)]
    #[case::beyond_in_x(40.0, 0.0, 740.0)]
    #[case::beyond_in_both_axes(34.0, 42.5, 1103.0)]
    fn delta_delay_follows_the_samples(#[case] dx: f64, #[case] dy: f64, #[case] ps: f64) {
        let delay = DeltaDelay::from_samples(&samples(&[5, REACH])).unwrap();
        assert!((delay.at(dx, dy) - ps).abs() < 1e-9, "{}", delay.at(dx, dy));
    }

    #[rstest]
    #[case::source_column(&[0], "(0,0)")]
    #[case::far_columns(&[31, 32, 33, 34], "(31,0)")]
    fn delta_delay_rejects_an_offset_beyond_the_samples(
        #[case] missing: &[usize],
        #[case] offset: &str,
    ) {
        let error = DeltaDelay::from_samples(&samples(missing)).unwrap_err();
        assert!(error.to_string().contains(offset), "{error}");
    }
}
