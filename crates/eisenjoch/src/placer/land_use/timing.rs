use rustc_hash::FxHashMap;

use crate::context::{BelPin, Context};
use crate::netlist::{CellId, NetId};
use crate::placer::PlacerError;
use crate::sta::{
    CritNorm, DelayBounds, InterconnectModel, NetSink, PlacedEstimate, StaSession,
    NOTIONAL_CLASSLESS_PIPS,
};

use super::config::{CriticalityEstimate, TimingTerm};

fn failed(msg: impl Into<String>) -> PlacerError {
    PlacerError::PlacementFailed(msg.into())
}

/// Per-net multiplier `1 + weight * crit^exponent` on the interaction weights.
pub(super) struct NetScale(FxHashMap<NetId, f64>);

impl NetScale {
    pub(super) fn of(&self, net: NetId) -> f64 {
        self.0[&net]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Plane {
    at_origin: f64,
    per_dx: f64,
    per_dy: f64,
}

impl Plane {
    fn at(self, dx: f64, dy: f64) -> f64 {
        self.at_origin + self.per_dx * dx + self.per_dy * dy
    }
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    dx: f64,
    dy: f64,
    delay_ps: f64,
}

/// Least-squares plane `delay = c0 + cx |dx| + cy |dy|`; `None` when the samples span fewer than three directions.
fn fit_plane(samples: &[Sample]) -> Option<Plane> {
    let mut m = [[0.0f64; 3]; 3];
    let mut b = [0.0f64; 3];
    for s in samples {
        let v = [1.0, s.dx, s.dy];
        for r in 0..3 {
            for c in 0..3 {
                m[r][c] += v[r] * v[c];
            }
            b[r] += v[r] * s.delay_ps;
        }
    }
    let det = |m: &[[f64; 3]; 3]| {
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    };
    let d = det(&m);
    if d.abs() < 1e-9 {
        return None;
    }
    let solve = |col: usize| {
        let mut mc = m;
        (0..3).for_each(|r| mc[r][col] = b[r]);
        det(&mc) / d
    };
    Some(Plane {
        at_origin: solve(0),
        per_dx: solve(1),
        per_dy: solve(2),
    })
}

/// Interconnect delay between two zone-centroid positions, fitted to RustSTA pip delays
/// from one source pin near the die centre to every BEL pin the design's sinks use.
#[derive(Clone, Copy, Debug)]
struct ZoneDelay {
    early: Plane,
    late: Plane,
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
        let mut users: FxHashMap<_, usize> = FxHashMap::default();
        for s in sinks {
            let net = ctx.design.net(s.sink.net);
            let driver = net.driver().expect("a timed sink has a driver");
            *drivers.entry(bucket_port(driver)).or_default() += 1;
            *users
                .entry(bucket_port(net.users()[s.sink.user as usize]))
                .or_default() += 1;
        }
        let (&(source_bucket, source_port), _) = drivers
            .iter()
            .max_by_key(|&(&(b, p), &n)| (n, ctx.name_of(b), ctx.name_of(p)))
            .ok_or_else(|| failed("land_use timing: the design has no timed sink"))?;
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
        for &(bucket, port) in users.keys() {
            for &bel in ctx.bucket_bel_list(bucket).iter() {
                let Some(wire) = wire_of(bel, port) else {
                    continue;
                };
                let loc = ctx.bel(bel).loc();
                let (dx, dy) = (
                    f64::from((loc.x - origin.x).abs()),
                    f64::from((loc.y - origin.y).abs()),
                );
                match reached.get(ctx.chipdb().routing_graph().node(wire)) {
                    Some(d) => {
                        early.push(Sample {
                            dx,
                            dy,
                            delay_ps: f64::from(d.early_ps),
                        });
                        late.push(Sample {
                            dx,
                            dy,
                            delay_ps: f64::from(d.late_ps),
                        });
                    }
                    None => unreached += 1,
                }
            }
        }
        let fit = |samples: &[Sample]| {
            fit_plane(samples).ok_or_else(|| {
                failed(format!(
                    "land_use timing: {} delay samples from {} do not span a plane",
                    samples.len(),
                    ctx.name_of(source_port)
                ))
            })
        };
        let delay = Self {
            early: fit(&early)?,
            late: fit(&late)?,
        };
        log::info!(
            "[land_use] zone delay from {}.{} at ({},{}): {} samples, {unreached} unreached, {delay:?}",
            ctx.name_of(source_bucket),
            ctx.name_of(source_port),
            origin.x,
            origin.y,
            late.len()
        );
        Ok(delay)
    }

    fn between(self, a: (f64, f64), b: (f64, f64)) -> DelayBounds {
        let (dx, dy) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
        let ps = |plane: Plane| plane.at(dx, dy).round().max(0.0) as crate::common::DelayT;
        DelayBounds {
            early_ps: ps(self.early),
            late_ps: ps(self.late),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct TimedSink {
    sink: NetSink,
    driver: CellId,
    user: CellId,
}

/// RustSTA session whose net criticalities scale the interaction weights.
pub(super) struct Timing {
    pub term: TimingTerm,
    session: StaSession,
    sinks: Vec<TimedSink>,
    zone_delay: Option<ZoneDelay>,
}

impl Timing {
    /// Times the design with zero interconnect delay; fails when no clock constrains any sink.
    pub(super) fn ideal(ctx: &Context, term: TimingTerm) -> Result<Self, PlacerError> {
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
            session,
            sinks,
            zone_delay,
        })
    }

    /// `1 + weight * crit^exponent` per net, `crit` the largest WNS-relaxed sink criticality.
    pub(super) fn scale(&self, ctx: &Context) -> Result<NetScale, PlacerError> {
        let sta = |e: crate::sta::StaSessionError| failed(format!("land_use timing: {e}"));
        let mut crit: FxHashMap<NetId, f64> = ctx
            .design
            .iter_alive_nets()
            .map(|(net, _)| (net, 0.0))
            .collect();
        let mut timed = 0usize;
        for s in &self.sinks {
            if let Some(c) = self
                .session
                .normalised_criticality(s.sink, CritNorm::WnsRelaxed)
                .map_err(sta)?
            {
                timed += 1;
                let net = crit
                    .get_mut(&s.sink.net)
                    .expect("every alive net has an entry");
                *net = net.max(c);
            }
        }
        if timed == 0 {
            return Err(failed(format!(
                "land_use timing: none of {} timed sinks has a setup criticality; constrain a clock with add_clock, constrain_clocks or apply_sdc",
                self.sinks.len()
            )));
        }
        let above_half = crit.values().filter(|&&c| c > 0.5).count();
        let wns = self
            .session
            .pair_budgets()
            .iter()
            .map(|b| b.wns_ns)
            .fold(f64::INFINITY, f64::min);
        log::info!(
            "[land_use] timing: {timed}/{} sinks timed, {above_half} nets with crit > 0.5, WNS {wns:.3} ns",
            self.sinks.len()
        );
        let TimingTerm {
            weight, exponent, ..
        } = self.term;
        Ok(NetScale(
            crit.into_iter()
                .map(|(net, c)| (net, 1.0 + weight * c.powf(exponent)))
                .collect(),
        ))
    }

    /// Re-times the design with zone-centroid delays; `position` maps a cell to its tile coordinates.
    pub(super) fn refresh(
        &mut self,
        same_row: impl Fn(CellId, CellId) -> bool,
        position: impl Fn(CellId) -> Result<(f64, f64), PlacerError>,
    ) -> Result<(), PlacerError> {
        let zone_delay = self
            .zone_delay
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
    #[case::upstream_xilinx_estimate(800.0, 50.0, 50.0)]
    #[case::vertical_dearer(120.0, 30.0, 70.0)]
    fn fit_recovers_a_planted_plane(#[case] c0: f64, #[case] cx: f64, #[case] cy: f64) {
        let samples: Vec<Sample> = (0..20)
            .flat_map(|dx| (0..15).map(move |dy| (f64::from(dx), f64::from(dy))))
            .map(|(dx, dy)| Sample {
                dx,
                dy,
                delay_ps: c0 + cx * dx + cy * dy,
            })
            .collect();
        let plane = fit_plane(&samples).unwrap();
        for (got, want) in [
            (plane.at_origin, c0),
            (plane.per_dx, cx),
            (plane.per_dy, cy),
        ] {
            assert!((got - want).abs() < 1e-6, "{plane:?}");
        }
    }
}
