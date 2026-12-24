//! Router trait and implementations.
//!
//! - [`search`] is the A* kernel, lookahead and canned query that every router
//!   (and the placer's routability check) searches with.
//! - [`net`], [`negotiation`] and [`validate`] are the per-net operations,
//!   PathFinder congestion state and post-route checks the routers share.
//! - [`Router`] is what a router implements and [`scope`] is what one request may change.
//! - [`tie_off`] binds a constant net onto a wire no sink needs and configures unused BELs.
//! - [`nroute`] and [`raster`] are the routers, and [`route`] is the entry every
//!   design-level caller routes through; [`gaps`] fills the open parts of written
//!   paths and binds nothing; [`edit`] makes
//!   arc-level edits on a routed context, [`timing_refine`] reroutes the example
//!   fabric for delay, and [`native`] hands routing to nextpnr-generic.

pub mod edit;
pub mod gaps;
pub mod lut_permutation;
pub mod native;
pub mod negotiation;
pub mod net;
pub mod nroute;
pub mod raster;
pub mod scope;
pub mod search;
pub mod tie_off;
pub mod timing_refine;
pub mod validate;

pub use native::NativeRouter2;
pub use negotiation::{NegotiationCfg, NegotiationState};
pub use nroute::NRoute;
pub use raster::RasterRouter;
pub use scope::RouteScope;

use crate::chipdb::PipId;
use crate::common::DelayT;
use crate::context::{Context, XILINX_UARCH};
use crate::netlist::NetId;
use lut_permutation::{fixup_lut_permutations, LutPermutationError};
use net::collect_routable_nets;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, strum::EnumString, strum::IntoStaticStr, strum::VariantNames,
)]
pub enum RouterKind {
    #[strum(serialize = "nroute")]
    NRoute,
    #[strum(serialize = "raster")]
    Raster,
    #[strum(serialize = "corridor")]
    Corridor,
    #[strum(serialize = "native-router2")]
    NativeRouter2,
}

/// What a router still finds congested when it gives up, in the unit it counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Congested {
    OverusedNodes(usize),
    Tiles(usize),
}

impl std::fmt::Display for Congested {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Congested::OverusedNodes(n) => write!(f, "{n} routing nodes still overused"),
            Congested::Tiles(n) => write!(f, "{n} tiles still congested"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RouterError {
    #[error("Failed to route net {0}: no path found")]
    NoPath(String),
    #[error("Routing failed after {0} iterations, {1}")]
    Congestion(usize, Congested),
    /// The payload is the multi-line diagnostic from [`validate::validate_all_routed`].
    #[error("{0}")]
    ValidationFailed(String),
    #[error("net {net} sinks port {port} of cell {cell}, whose BEL has no wire for that pin; fix the placement or the chipdb's BEL pins")]
    SinkWireMissing {
        net: String,
        cell: String,
        port: String,
    },
    #[error("net {net} has source wire {wire}, which net {owner} holds; unroute {owner} or reroute the design")]
    SourceWireTaken {
        net: String,
        wire: String,
        owner: String,
    },
    #[error("net {0} appears more than once in the nets to route; pass each net once")]
    RepeatedNet(String),
    #[error("committing net {net} was rejected at wire {wire}")]
    CommitRejected { net: String, wire: String },
    #[error("net {net} drives wire {wire} through pip {pip:?}, but its tree already drives it through pip {held:?}")]
    SecondDriver {
        net: String,
        wire: String,
        held: PipId,
        pip: PipId,
    },
    #[error("negotiation at iteration {iteration} leaves no edge cost for present congestion: the largest weighted pip cost {max_pip_cost} plus {wire_cost_scale} times the uncongested wire cost {uncongested_wire_cost} (base, history and hint) exceeds the A* edge cost limit {edge_cost_limit}; lower max_criticality, base_cost or history_cost_multiplier")]
    CostRange {
        iteration: usize,
        max_pip_cost: f64,
        wire_cost_scale: f64,
        uncongested_wire_cost: f64,
        edge_cost_limit: DelayT,
    },
    #[error("net {net} raised a node's usage to {usage} at iteration {iteration}, which at present cost {present_cost} prices an edge above the A* edge cost limit {edge_cost_limit} for the searches after it; lower present_cost_growth or present_cost_multiplier")]
    UsageRange {
        iteration: usize,
        net: String,
        usage: u32,
        present_cost: f64,
        edge_cost_limit: DelayT,
    },
    #[error("max_criticality must lie in [0, 1), got {0}")]
    CriticalityCap(f64),
    #[error("max_criticality {max_criticality} weights the largest pip cost to {weighted_max_pip_cost}, above the {pip_cost_room} the A* edge cost limit leaves beside the uncongested wire cost; this chipdb allows max_criticality up to {max_allowed}")]
    CriticalityRange {
        max_criticality: f64,
        weighted_max_pip_cost: f64,
        pip_cost_room: DelayT,
        max_allowed: f64,
    },
    #[error("criticality_exponent must be positive and finite, got {0}")]
    CriticalityExponent(f64),
    #[error("timing-driven routing needs a defined clock and the design has none; define one with add_clock or an SDC create_clock, or route with timing off")]
    NoClock,
    #[error(transparent)]
    Timing(#[from] crate::sta::StaSessionError),
    #[error(transparent)]
    Cancelled(#[from] crate::live::Cancelled),
    #[error("Legalise LUT input permutations: {0}")]
    LutPermutation(#[from] LutPermutationError),
    #[error("{0:#}")]
    NativeRouter2(#[from] anyhow::Error),
    #[error("Router error: {0}")]
    Generic(String),
}

pub trait Router {
    type Config;

    /// Connects every sink of the scope's nets, growing each net from the wires it holds and
    /// ripping up only wires that [`RouteScope::can_rip`] allows. It may fail with partial
    /// trees bound, since [`Self::route_nets`] undoes them.
    fn route_scope(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        scope: &RouteScope,
    ) -> Result<(), RouterError>;

    /// Connects every sink of `nets`, keeping every wire that is bound when it starts. An
    /// error leaves every net as it was.
    fn route_nets(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        nets: &[NetId],
    ) -> Result<(), RouterError> {
        RouteScope::new(ctx, nets)?.attempt(ctx, |ctx, scope| self.route_scope(ctx, cfg, scope))
    }

    /// [`Self::route_nets`] for one net.
    fn route_net(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        net: NetId,
    ) -> Result<(), RouterError> {
        self.route_nets(ctx, cfg, &[net])
    }

    /// [`Self::route_nets`] for every net with a driver and a user.
    fn route(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), RouterError> {
        let nets = collect_routable_nets(ctx);
        self.route_nets(ctx, cfg, &nets)
    }
}

/// Route `nets` with `router`, then on the xilinx uarch move LUT inputs onto their routed pins
/// with [`fixup_lut_permutations`], then check the trees of `nets` with
/// [`validate::validate_nets`]. Fails with the router's, the fixup's or the validator's error,
/// leaving the trees of `nets` as they were.
pub fn route<R: Router>(
    ctx: &mut Context,
    router: &R,
    cfg: &R::Config,
    nets: &[NetId],
) -> Result<(), RouterError> {
    RouteScope::new(ctx, nets)?.attempt(ctx, |ctx, scope| {
        router.route_scope(ctx, cfg, scope)?;
        if ctx.chipdb().uarch() == XILINX_UARCH {
            let fixup = fixup_lut_permutations(ctx)?;
            log::info!(
                "Moved the inputs of {} LUTs onto their routed pins, replacing {} permutation pips",
                fixup.luts,
                fixup.replaced_pips
            );
        }
        validate::validate_nets(ctx, scope.nets())
    })
}
