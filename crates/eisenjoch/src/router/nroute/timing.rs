//! The STA session of a timing-driven run, which turns routed delays into delay weights.

use std::time::{Duration, Instant};

use rustc_hash::{FxHashMap, FxHashSet};

use super::config::TimingDrivenCfg;
use super::costs::{DelayWeight, SinkWeights};
use super::plans::NetPlan;
use super::route_tree::{plan_delay, tree_parents};
use crate::chipdb::WireId;
use crate::context::Context;
use crate::netlist::NetId;
use crate::router::RouterError;
use crate::sta::{
    CritNorm, InterconnectModel, InterconnectStage, NetSink, PlacedEstimate, SlackSummary,
    StaSession, StaSessionError,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct SinkPin {
    pub(super) sink: NetSink,
    pub(super) wire: WireId,
    pub(super) timed: bool,
}

pub(super) fn sink_pins(
    ctx: &Context,
    session: &StaSession,
    net: NetId,
) -> Result<Vec<SinkPin>, StaSessionError> {
    let mut pins = Vec::new();
    for (user, pin) in ctx.design.net(net).users().iter().enumerate() {
        if !pin.is_valid() {
            continue;
        }
        let Ok(wire) = ctx.cell_pin_wire(*pin) else {
            continue;
        };
        let user = u32::try_from(user).expect("net user index fits in u32");
        let sink = NetSink { net, user };
        let timed = match session.connection_delay(sink) {
            Ok(_) => true,
            Err(
                StaSessionError::IdealClockSink(_)
                | StaSessionError::UnclockedClockSink(_)
                | StaSessionError::UntimedSink { .. },
            ) => false,
            Err(error) => return Err(error),
        };
        pins.push(SinkPin { sink, wire, timed });
    }
    Ok(pins)
}

pub(super) struct TimingDriven {
    pub(super) cfg: TimingDrivenCfg,
    pub(super) model: InterconnectModel,
    pub(super) session: StaSession,
    /// Setup with every connection at the least delay its placement allows.
    pub(super) setup_bound: SlackSummary,
    pub(super) pins: FxHashMap<NetId, Vec<SinkPin>>,
    pub(super) routed: FxHashSet<NetId>,
}

impl TimingDriven {
    pub(super) fn build(
        ctx: &Context,
        cfg: TimingDrivenCfg,
        nets: &[NetId],
    ) -> Result<Self, RouterError> {
        if !(0.0..1.0).contains(&cfg.max_criticality) {
            return Err(RouterError::CriticalityCap(cfg.max_criticality));
        }
        if !(cfg.criticality_exponent > 0.0 && cfg.criticality_exponent.is_finite()) {
            return Err(RouterError::CriticalityExponent(cfg.criticality_exponent));
        }
        let model = InterconnectModel::new(ctx, cfg.classless_pips, PlacedEstimate::ExactSearch)
            .map_err(StaSessionError::from)?;
        let session = StaSession::build(ctx, model.clone(), InterconnectStage::Placed)?
            .with_clock_skew(ctx)?;
        let clocks = &session.sta().session().state().constraints.clocks;
        if clocks.is_empty() {
            return Err(RouterError::NoClock);
        }
        let pins = nets
            .iter()
            .map(|&net| Ok((net, sink_pins(ctx, &session, net)?)))
            .collect::<Result<_, StaSessionError>>()?;
        Ok(Self {
            cfg,
            model,
            setup_bound: session.setup_summary(),
            session,
            pins,
            routed: FxHashSet::default(),
        })
    }

    pub(super) fn weights(&self, net: NetId, norm: CritNorm) -> Result<SinkWeights, RouterError> {
        let mut weights = FxHashMap::default();
        for pin in &self.pins[&net] {
            let criticality = self.session.normalised_criticality(pin.sink, norm)?;
            let weight = match criticality {
                None => DelayWeight::UNIT,
                Some(crit) => DelayWeight::of_criticality(
                    crit.powf(self.cfg.criticality_exponent)
                        .min(self.cfg.max_criticality),
                ),
            };
            weights.insert(pin.wire, weight);
        }
        Ok(SinkWeights::Timed(weights))
    }

    pub(super) fn refresh(
        &mut self,
        ctx: &Context,
        plans: &FxHashMap<NetId, NetPlan>,
        nets: &[NetId],
    ) -> Result<Duration, RouterError> {
        let start = Instant::now();
        let mut delays = Vec::new();
        for &net in nets {
            let plan = &plans[&net].plan;
            let parents = tree_parents(ctx, net, &plan.sink_routes);
            for pin in self.pins[&net].iter().filter(|pin| pin.timed) {
                let delay = plan_delay(ctx, &self.model, plan, &parents, pin.wire)
                    .map_err(StaSessionError::from)?;
                delays.push((pin.sink, delay));
            }
        }
        self.session.set_connection_delays(&delays)?;
        self.routed.extend(nets);
        Ok(start.elapsed())
    }

    pub(super) fn into_routed(self) -> RoutedTiming {
        RoutedTiming {
            session: self.session,
            routed: self.routed,
        }
    }
}

pub(super) fn sink_weights(
    timing: Option<&TimingDriven>,
    net: NetId,
) -> Result<SinkWeights, RouterError> {
    match timing {
        None => Ok(SinkWeights::Uniform),
        Some(timing) => timing.weights(net, timing.cfg.norm),
    }
}

/// Where the connection delays of a net in a [`RoutedTiming`] session come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DelaySource {
    Estimated,
    Routed,
}

/// The STA session of a timing-driven run: nets this run routed carry their
/// routed delays, every other net keeps its placed estimate.
#[derive(Debug)]
pub struct RoutedTiming {
    pub(super) session: StaSession,
    pub(super) routed: FxHashSet<NetId>,
}

impl RoutedTiming {
    pub fn session(&self) -> &StaSession {
        &self.session
    }

    pub fn delay_source(&self, net: NetId) -> Result<DelaySource, StaSessionError> {
        self.session.net_sinks(net)?;
        Ok(match self.routed.contains(&net) {
            true => DelaySource::Routed,
            false => DelaySource::Estimated,
        })
    }
}
