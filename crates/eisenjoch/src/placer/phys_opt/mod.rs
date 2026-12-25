//! Physical optimisation between placement and routing: netlist edits that fix timing
//! a move alone cannot, each placed where the tile stays legal.

mod hold_buffer;
mod lut_buffer;
pub(crate) mod setup;

pub use hold_buffer::{insert_hold_buffers, HoldBufferCfg, HoldBufferStats};
pub use setup::{optimise_setup, SetupOptCfg, SetupOptStats};

use std::fmt;

use crate::chipdb::{BelId, Loc};
use crate::common::IdString;
use crate::context::{fixup_lut_pairs, BucketGrid, Context};
use crate::netlist::{CellId, CellPin};
use crate::packer::helpers::disconnect_port;
use crate::placer::PlacerError;
use crate::router::nroute::{optimise_with_trial_routes, TrialRouteCfg, TrialRouteOutcome};
use crate::sta::{
    DelayBounds, InterconnectError, InterconnectModel, InterconnectStage, NetSink, StaSession,
    StaSessionError,
};

const PS_PER_NS: f64 = 1_000.0;

/// What each step of [`phys_opt`] did, in order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PhysOptStats {
    pub setup: SetupOptStats,
    pub hold: HoldBufferStats,
    pub trial_routes: TrialRouteOutcome,
}

impl fmt::Display for PhysOptStats {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            setup,
            hold,
            trial_routes,
        } = self;
        write!(
            f,
            "{} moves and {} replicas took placed setup WNS from {:.3} to {:.3} ns; \
             inserted {} hold buffers, {} large hold violations left to the router; {trial_routes}",
            setup.moves,
            setup.replicas,
            setup.before.wns_ns,
            setup.after.wns_ns,
            hold.buffers,
            hold.unfixed_endpoints
        )
    }
}

/// Optimise setup, then buffer the hold violations too large for the router's detours within
/// the setup slack that leaves. Last, fix the LUT pairs and raise setup slack again with
/// trial routes.
pub fn phys_opt(ctx: &mut Context) -> Result<PhysOptStats, PlacerError> {
    let setup = optimise_setup(ctx, &SetupOptCfg::default())?;
    let hold = insert_hold_buffers(ctx, &HoldBufferCfg::default())?;
    fixup_lut_pairs(ctx);
    Ok(PhysOptStats {
        setup,
        hold,
        trial_routes: optimise_with_trial_routes(ctx, &TrialRouteCfg::default())?,
    })
}

/// The BELs of `grid` by growing Chebyshev distance from `centre`, every tile once.
fn nearest_bels(grid: BucketGrid<'_>, centre: Loc) -> impl Iterator<Item = BelId> + '_ {
    (0..grid.width().max(grid.height()))
        .flat_map(move |radius| {
            (-radius..=radius).flat_map(move |dy| {
                let step = match dy.abs() == radius {
                    true => 1,
                    false => (2 * radius).max(1),
                };
                (-radius..=radius)
                    .step_by(step as usize)
                    .map(move |dx| (centre.x + dx, centre.y + dy))
            })
        })
        .flat_map(move |(x, y)| grid.at(x, y).iter().copied())
}

/// The timed connections into the cell of `pin` that are no endpoint, in port order.
fn inputs(ctx: &Context, session: &StaSession, pin: CellPin) -> Result<Vec<NetSink>, PlacerError> {
    let mut inputs = Vec::new();
    for (&port, data) in ctx.design.cell(pin.cell).ports() {
        let (Some(net), Some(user)) = (data.net(), data.user_idx()) else {
            continue;
        };
        let is_endpoint = session
            .sta()
            .endpoint_slack(CellPin::new(pin.cell, port))
            .is_some();
        if !is_endpoint && session.timed_users(net)?.contains(&user) {
            inputs.push(NetSink { net, user });
        }
    }
    inputs.sort_unstable();
    Ok(inputs)
}

/// The placed delay into `sink`, or `None` when its pin has no path from the fabric.
fn connection_delay(
    ctx: &Context,
    model: &InterconnectModel,
    sink: CellPin,
) -> Result<Option<DelayBounds>, PlacerError> {
    let port = ctx.design.cell(sink.cell).port_data(sink.port);
    let port = port.expect("a connected pin has a port");
    let net = port.net().expect("a connected pin has a net");
    let user = port.user_idx().expect("a sink pin uses its net");
    match model.net_delays(ctx, InterconnectStage::Placed, net, &[user]) {
        Ok(delays) => Ok(Some(delays[0].1)),
        Err(InterconnectError::Unreachable { .. }) => Ok(None),
        Err(error) => Err(StaSessionError::from(error).into()),
    }
}

/// A name that no cell and no net has, for a cell this pass adds and the net it drives.
fn unused_name(ctx: &Context, stem: &str) -> IdString {
    (0..=ctx.design.num_cells() + ctx.design.num_nets())
        .map(|n| ctx.id(format!("{stem}${n}").as_str()))
        .find(|&name| {
            ctx.design.cell_by_name(name).is_none() && ctx.design.net_by_name(name).is_none()
        })
        .expect("one name more than there are cells and nets")
}

/// Remove a cell this pass added and the net of the same name, which no sink uses any more.
fn remove_added(ctx: &mut Context, cell: CellId) {
    let info = ctx.design.cell(cell);
    let (name, bel) = (info.name, info.bel);
    let ports: Vec<IdString> = info.ports().keys().copied().collect();
    if let Some(bel) = bel {
        ctx.unbind_bel(bel);
    }
    for port in ports {
        disconnect_port(ctx, cell, port);
    }
    ctx.design.remove_cell(name);
    ctx.design.remove_net(name);
}
