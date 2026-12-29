//! What the user sets for an nRoute run.

use std::num::NonZeroU32;

use super::costs::SinkWeights;
use super::route_tree::kept_where;
use super::NRouteState;
use crate::context::Context;
use crate::router::negotiation::NegotiationCfg;
use crate::router::net::{RoutePlan, SinkRoute};
use crate::sta::{ClasslessPips, CritNorm, NOTIONAL_CLASSLESS_PIPS};

/// From this criticality on, a connection reroutes every pass and its net grows
/// by [`SinkOrder::Criticality`](super::costs::SinkOrder::Criticality).
pub const PRIORITY_CRITICALITY: f64 = 0.95;

#[derive(Clone)]
pub struct NRouteCfg {
    pub negotiation: NegotiationCfg,
    /// Negotiation iterations after the initial pass.
    pub max_iterations: usize,
    /// Tiles around each net's bounding box before any growth. A sink with no
    /// path inside its net's box searches the whole device from then on.
    pub bb_margin: i32,
    /// Passes a net ends on an overused wire before its margin grows again.
    pub bb_growth_period: NonZeroU32,
    pub verbose: bool,
    /// Weight each sink's delay by its STA criticality; `None` routes for congestion only.
    pub timing: Option<TimingDrivenCfg>,
    /// Which connections each negotiation pass after the first reroutes.
    pub rip_up: RipUp,
}

impl Default for NRouteCfg {
    fn default() -> Self {
        Self {
            negotiation: NegotiationCfg {
                present_cost_multiplier: 1.0,
                history_cost_multiplier: 0.5,
                history_decay: 1.0,
                history_present_share: 0.6,
                initial_present_cost: 0.33,
                ..NegotiationCfg::default()
            },
            max_iterations: 50,
            bb_margin: 3,
            bb_growth_period: NonZeroU32::new(2).expect("2 is non-zero"),
            verbose: false,
            timing: None,
            rip_up: RipUp::default(),
        }
    }
}

/// Which connections a negotiation pass rips up and reroutes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RipUp {
    /// Every connection of every net, each net replanned from the wires it held before nRoute.
    EveryConnection,
    /// At each net's turn, the connections of criticality [`PRIORITY_CRITICALITY`]
    /// or more and those whose sink-to-source path then crosses an overused wire,
    /// tested as upstream nextpnr router2 tests arcs. Every other path stays, and
    /// the ripped connections regrow from the wires their net keeps.
    #[default]
    OverusedConnections,
}

impl RipUp {
    /// The connections of `plan` that stay, or `None` when all do.
    pub(super) fn kept(
        self,
        ctx: &Context,
        state: &NRouteState,
        plan: &RoutePlan,
        weights: &SinkWeights,
    ) -> Option<Vec<SinkRoute>> {
        match self {
            Self::EveryConnection => Some(Vec::new()),
            Self::OverusedConnections => {
                kept_where(ctx, state, plan, |sink| !weights.is_critical(sink))
            }
        }
    }
}

/// Criticality c = min(max_criticality, crit^criticality_exponent) sets the
/// delay weight 1 / (1 - c) of a sink's A* edge cost.
#[derive(Debug, Clone, Copy)]
pub struct TimingDrivenCfg {
    pub criticality_exponent: f64,
    pub max_criticality: f64,
    pub norm: CritNorm,
    pub classless_pips: ClasslessPips,
    /// Once negotiation has converged, most passes that reroute the nets failing setup,
    /// and as many again that reroute the worst path. A pass that improves neither WNS
    /// nor TNS is undone.
    pub setup_repair_passes: usize,
    /// Then lengthen the routes of paths failing hold, beyond setup slack if needed.
    pub hold_fix: bool,
}

impl Default for TimingDrivenCfg {
    fn default() -> Self {
        Self {
            criticality_exponent: 1.0,
            max_criticality: 0.99,
            norm: CritNorm::WnsRelaxed,
            classless_pips: NOTIONAL_CLASSLESS_PIPS,
            setup_repair_passes: 10,
            hold_fix: true,
        }
    }
}
