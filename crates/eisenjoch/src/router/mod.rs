//! Router trait and implementations.
//!
//! - [`search`] is the A* kernel, lookahead and canned query that every router
//!   (and the placer's routability check) searches with.
//! - [`net`], [`negotiation`] and [`validate`] are the per-net operations,
//!   PathFinder congestion state and post-route checks the routers share.
//! - [`router1`], [`router2`] and [`raster`] are the routers; [`edit`] makes
//!   arc-level edits on a routed context, [`timing_refine`] reroutes the example
//!   fabric for delay, and [`native`] hands routing to nextpnr-generic.

pub mod edit;
pub mod native;
pub mod negotiation;
pub mod net;
pub mod raster;
pub mod router1;
pub mod router2;
pub mod search;
pub mod timing_refine;
pub mod validate;

pub use negotiation::{NegotiationCfg, NegotiationState};
pub use raster::RasterRouter;
pub use router1::Router1;
pub use router2::Router2;

use crate::context::Context;
use crate::netlist::NetId;

#[derive(Debug, thiserror::Error)]
pub enum RouterError {
    #[error("Failed to route net {0}: no path found")]
    NoPath(String),
    #[error("Routing failed after {0} iterations, {1} nets still congested")]
    Congestion(usize, usize),
    /// The payload is the multi-line diagnostic from [`validate::validate_all_routed`].
    #[error("{0}")]
    ValidationFailed(String),
    #[error("committing net {net} was rejected at wire {wire}")]
    CommitRejected { net: String, wire: String },
    #[error("negotiation at iteration {iteration} prices a wire at {wire_cost}, beyond the A* cost range")]
    CostRange { iteration: usize, wire_cost: f64 },
    #[error("max_criticality must lie in [0, 1), got {0}")]
    CriticalityCap(f64),
    #[error("criticality_exponent must be positive and finite, got {0}")]
    CriticalityExponent(f64),
    #[error("timing-driven routing needs a defined clock and the design has none; define one with add_clock or an SDC create_clock, or route with timing off")]
    NoClock,
    #[error(transparent)]
    Timing(#[from] crate::sta::StaSessionError),
    #[error(transparent)]
    Cancelled(#[from] crate::live::Cancelled),
    #[error("Router error: {0}")]
    Generic(String),
}

pub trait Router {
    type Config;

    /// Routes every unrouted net.
    fn route(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), RouterError>;

    /// Routes one net for incremental flows; the default reports it unsupported.
    fn route_net(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        net: NetId,
    ) -> Result<(), RouterError> {
        let _ = (ctx, cfg, net);
        Err(RouterError::Generic(
            "incremental routing not supported by this algorithm".into(),
        ))
    }

    fn route_nets(
        &self,
        ctx: &mut Context,
        cfg: &Self::Config,
        nets: &[NetId],
    ) -> Result<(), RouterError> {
        for &net in nets {
            self.route_net(ctx, cfg, net)?;
        }
        Ok(())
    }
}
