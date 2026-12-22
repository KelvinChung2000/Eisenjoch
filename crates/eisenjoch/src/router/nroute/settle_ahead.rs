//! Reverse tables hold no congestion, so all nets can extend theirs at once
//! before a sweep routes the nets one by one.

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::WireId;
use crate::context::Context;
use crate::netlist::NetId;

use super::{
    compute_route_nroute, Negotiation, NetMargins, RivalCosts, RouterError, SinkCostToGo,
    SinkCostsToGo, SinkOrder, SinkWeights,
};
use crate::router::net::{RoutePlan, SinkRoute};

/// How a sweep is about to reroute one net.
pub(super) struct Reroute {
    pub kept: Vec<SinkRoute>,
    pub weights: SinkWeights,
    pub order: SinkOrder,
}

/// What happens to the tables of sinks that keep their route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IdleTables {
    Kept,
    Freed,
}

/// Route every net `reroute` names under the present costs, all in parallel,
/// and drop the routes: only the tables the searches extend remain. No net
/// reads another's tables, so the result is the same for any thread count.
pub(super) fn settle_ahead(
    ctx: &Context,
    negotiation: &Negotiation,
    margins: &NetMargins,
    costs_to_go: &mut FxHashMap<NetId, SinkCostsToGo>,
    idle: IdleTables,
    reroute: impl Fn(NetId) -> Result<Option<Reroute>, RouterError> + Sync,
) -> Result<(), RouterError> {
    let nets: Vec<(&NetId, &mut SinkCostsToGo)> = costs_to_go.iter_mut().collect();
    nets.into_par_iter()
        .with_max_len(1)
        .try_for_each(|(&net, tables)| {
            let reroute = reroute(net)?;
            if idle == IdleTables::Freed {
                free_idle(tables, reroute.as_ref());
            }
            let Some(Reroute {
                kept,
                weights,
                order,
            }) = reroute
            else {
                return Ok(());
            };
            let planned = &negotiation.plans[&net];
            let own: FxHashSet<WireId> = planned.wires.iter().copied().collect();
            compute_route_nroute(
                ctx,
                RoutePlan {
                    net,
                    source_wire: planned.plan.source_wire,
                    sink_routes: kept,
                },
                RivalCosts::without(&negotiation.state, &own),
                margins.of(net),
                &weights,
                order,
                tables,
            )
            .map(|_| ())
        })
}

fn free_idle(tables: &mut SinkCostsToGo, reroute: Option<&Reroute>) {
    let kept: Option<FxHashSet<WireId>> =
        reroute.map(|reroute| reroute.kept.iter().map(|route| route.sink_wire).collect());
    tables.retain(|sink, table| match table {
        SinkCostToGo::NetBox(_) => kept.as_ref().is_some_and(|kept| !kept.contains(sink)),
        SinkCostToGo::Device(_) | SinkCostToGo::ConstantDevice => true,
    });
    tables.shrink_to_fit();
}
