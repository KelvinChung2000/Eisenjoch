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

// ---------------------------------------------------------------------------
// Unified error type
// ---------------------------------------------------------------------------

/// Errors that can occur during routing.
#[derive(Debug, thiserror::Error)]
pub enum RouterError {
    /// A* search could not find any path for the named net.
    #[error("Failed to route net {0}: no path found")]
    NoPath(String),
    /// Routing did not converge within the iteration limit.
    #[error("Routing failed after {0} iterations, {1} nets still congested")]
    Congestion(usize, usize),
    /// Post-route validation against the cell netlist failed.
    ///
    /// The payload is a multi-line diagnostic produced by
    /// [`validate::validate_all_routed`].
    #[error("{0}")]
    ValidationFailed(String),
    /// A converged plan could not bind a wire in the context.
    #[error("committing net {net} was rejected at wire {wire}")]
    CommitRejected { net: String, wire: String },
    /// A negotiated wire cost left the integer range the A* kernel sums in.
    #[error("negotiation at iteration {iteration} prices a wire at {wire_cost}, beyond the A* cost range")]
    CostRange { iteration: usize, wire_cost: f64 },
    /// The timing-driven cost needs a criticality cap in [0, 1).
    #[error("max_criticality must lie in [0, 1), got {0}")]
    CriticalityCap(f64),
    /// The timing-driven cost needs a positive, finite criticality exponent.
    #[error("criticality_exponent must be positive and finite, got {0}")]
    CriticalityExponent(f64),
    /// Timing-driven routing found no defined clock, so every connection is unconstrained.
    #[error("timing-driven routing needs a defined clock and the design has none; define one with add_clock or an SDC create_clock, or route with timing off")]
    NoClock,
    /// The STA behind the timing-driven cost failed.
    #[error(transparent)]
    Timing(#[from] crate::sta::StaSessionError),
    /// The viewer cancelled the flow.
    #[error(transparent)]
    Cancelled(#[from] crate::live::Cancelled),
    /// Generic router error.
    #[error("Router error: {0}")]
    Generic(String),
}

/// Trait for routing algorithms.
pub trait Router {
    type Config;

    /// Full routing of all unrouted nets.
    fn route(&self, ctx: &mut Context, cfg: &Self::Config) -> Result<(), RouterError>;

    /// Route a single net. Used by incremental flows.
    ///
    /// Default: returns error indicating incremental routing is not supported.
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

    /// Route a set of nets. Used by incremental flows.
    ///
    /// Default: calls `route_net()` for each net.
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
