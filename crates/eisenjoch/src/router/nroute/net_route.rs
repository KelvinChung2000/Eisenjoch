//! The routing of one net: each sink in turn searches the tree its net has grown so far.

#[cfg(feature = "router-profile")]
use std::time::Instant;

use rustc_hash::{FxHashMap, FxHashSet};

use super::cost_to_go::CostToGo;
use super::costs::{
    floor_penalty, DelayWeight, NRouteCostModel, RivalCosts, SinkOrder, SinkWeights, TreeGrowth,
};
use super::forward_field::ForwardField;
#[cfg(feature = "router-profile")]
use super::profile;
use super::route_tree::delays_from_source;
use super::two_heap::two_heap_search;
use super::NRouteState;
use crate::chipdb::{PipId, WireId};
use crate::context::Context;
use crate::metrics::{compute_bbox, BoundingBox};
use crate::netlist::NetId;
use crate::router::net::{
    collect_sink_wires, net_tree, path_wires, source_wire_const_value, RoutePlan, SinkRoute,
};
use crate::router::search::astar::{uphill_search_to, UphillGoal, VisitBudget};
use crate::router::RouterError;

/// A* from `sources` to the sink of `cost_to_go` inside its box, under the negotiation costs
/// in `state`, with the delay term of every edge scaled by `weight`. `cost_to_go` settles only
/// as far as the search needs it, towards `sources` when `field` holds them. The search has no
/// visit cap, so `None` means no path inside the box.
pub fn astar_route_nroute(
    ctx: &Context,
    sources: &FxHashSet<WireId>,
    net: NetId,
    state: &NRouteState,
    cost_to_go: &mut CostToGo,
    weight: DelayWeight,
    field: Option<&mut ForwardField>,
) -> Option<Vec<PipId>> {
    let costs = NRouteCostModel {
        rivals: RivalCosts::new(state),
        net,
        bbox: *cost_to_go.bbox(),
        weight,
        growth: &TreeGrowth::Free,
    };
    route_from_tree(ctx, sources, &costs, cost_to_go, field)
}

pub(super) fn route_from_tree(
    ctx: &Context,
    tree: &FxHashSet<WireId>,
    costs: &NRouteCostModel,
    cost_to_go: &mut CostToGo,
    mut field: Option<&mut ForwardField>,
) -> Option<Vec<PipId>> {
    cost_to_go.fit_weight(ctx, costs.weight);
    if let Some(field) = field.as_deref_mut() {
        let seeds = tree.iter().map(|&wire| (wire, costs.growth.delay(wire)));
        field.fit_weight(ctx, cost_to_go.weight(), seeds);
    }
    #[cfg(feature = "router-profile")]
    let start = Instant::now();
    let result = two_heap_search(ctx, costs, tree, cost_to_go, field);
    #[cfg(feature = "router-profile")]
    profile::record_forward_search(ctx, costs, cost_to_go, tree, &result, start.elapsed());
    result.path
}

pub(super) fn route_from_constant(
    ctx: &Context,
    tree: &FxHashSet<WireId>,
    costs: &NRouteCostModel,
    sink_wire: WireId,
    const_val: i32,
) -> Option<Vec<PipId>> {
    let is_goal = |ctx: &Context, wire: WireId| match tree.contains(&wire) {
        true => Some(UphillGoal::Held),
        false => (source_wire_const_value(ctx, wire) == const_val).then_some(UphillGoal::Claimed),
    };
    #[cfg(feature = "router-profile")]
    let start = Instant::now();
    let result = uphill_search_to(ctx, costs, sink_wire, is_goal, VisitBudget::Unbounded);
    #[cfg(feature = "router-profile")]
    profile::record_constant_search(costs.net, sink_wire, &result, start.elapsed());
    result.path
}

/// The cost-to-go of a signal sink, over the box of its net until that box holds no path to
/// the sink and over the whole device from then on.
pub(super) struct SinkTable {
    pub(super) cost_to_go: CostToGo,
    pub(super) spans_device: bool,
}

/// What a net keeps between its reroutes.
#[derive(Default)]
pub(super) struct NetTables {
    pub(super) sinks: FxHashMap<WireId, SinkTable>,
    /// The sinks of a constant net that search the whole device.
    pub(super) device_constants: FxHashSet<WireId>,
    /// Nodes the forward field settled last time, which the next one may too.
    pub(super) field_settles: usize,
}

impl NetTables {
    pub(super) fn device_sinks(&self) -> usize {
        let signals = self.sinks.values().filter(|table| table.spans_device);
        signals.count() + self.device_constants.len()
    }
}

pub(super) fn device_box(ctx: &Context) -> BoundingBox {
    let chipdb = ctx.chipdb();
    BoundingBox {
        x0: 0,
        y0: 0,
        x1: chipdb.width() - 1,
        y1: chipdb.height() - 1,
    }
}

/// The margin of the smallest box a cost-to-go covers, and the factor to the next.
pub(super) const TABLE_MARGIN: i32 = 10;

pub(super) const TABLE_MARGIN_STEP: i32 = 8;

/// The box the tables of a net with `margin` cover. It holds the net's search
/// box, so their distances stay lower bounds, and changes only on every third
/// doubling of the margin, so they outlive most of its growth.
pub(super) fn table_box(ctx: &Context, net: NetId, margin: i32) -> BoundingBox {
    let mut margins = std::iter::successors(Some(TABLE_MARGIN), |margin| {
        margin.checked_mul(TABLE_MARGIN_STEP)
    });
    let margin = margins.find(|&table| table >= margin);
    compute_bbox(ctx, net, margin.expect("a margin stays far below i32::MAX"))
}

/// The path from `tree` to the sink of `table`, or `None` when the device has none. A search in
/// the box of `field` that finds no path moves the sink to the whole device for good, where
/// `field` is no lower bound.
pub(super) fn route_signal_sink(
    ctx: &Context,
    tree: &FxHashSet<WireId>,
    costs: &NRouteCostModel,
    field: &mut ForwardField,
    table: &mut SinkTable,
) -> Option<Vec<PipId>> {
    let cost_to_go = &mut table.cost_to_go;
    if !table.spans_device {
        assert_eq!(
            cost_to_go.bbox(),
            field.bbox(),
            "the box of net {:?} is fixed while it routes",
            costs.net
        );
        let in_box = route_from_tree(ctx, tree, costs, cost_to_go, Some(field));
        if in_box.is_some() {
            return in_box;
        }
        let floor = floor_penalty(&costs.rivals.state.cfg);
        *cost_to_go = CostToGo::new(ctx, cost_to_go.sink(), device_box(ctx), floor);
        table.spans_device = true;
    }
    let costs = NRouteCostModel {
        bbox: *cost_to_go.bbox(),
        ..*costs
    };
    route_from_tree(ctx, tree, &costs, cost_to_go, None)
}

/// As [`route_signal_sink`], for a sink of a net that takes the constant `const_val`.
pub(super) fn route_constant_sink(
    ctx: &Context,
    tree: &FxHashSet<WireId>,
    costs: &NRouteCostModel,
    (sink_wire, const_val): (WireId, i32),
    device_constants: &mut FxHashSet<WireId>,
) -> Option<Vec<PipId>> {
    if !device_constants.contains(&sink_wire) {
        let in_box = route_from_constant(ctx, tree, costs, sink_wire, const_val);
        if in_box.is_some() {
            return in_box;
        }
        device_constants.insert(sink_wire);
    }
    let costs = NRouteCostModel {
        bbox: device_box(ctx),
        ..*costs
    };
    route_from_constant(ctx, tree, &costs, sink_wire, const_val)
}

/// Completes `partial`: every sink it lacks is routed toward the net's tree,
/// which holds the wires the net already binds and the pips `partial` keeps.
pub(super) fn compute_route_nroute(
    ctx: &Context,
    partial: RoutePlan,
    rivals: RivalCosts,
    bb_margin: i32,
    weights: &SinkWeights,
    order: SinkOrder,
    tables: &mut NetTables,
) -> Result<RoutePlan, RouterError> {
    let RoutePlan {
        net,
        source_wire,
        mut sink_routes,
    } = partial;
    let chipdb = ctx.chipdb();
    let const_val = source_wire_const_value(ctx, source_wire);
    let is_signal = const_val == 0;
    let mut tree = net_tree(ctx, net, source_wire);
    tree.extend(
        sink_routes
            .iter()
            .flat_map(|route| path_wires(chipdb, &route.pips)),
    );
    let kept_sinks: FxHashSet<WireId> = sink_routes.iter().map(|route| route.sink_wire).collect();
    let mut sinks = collect_sink_wires(ctx, net)?;
    sinks.retain(|sink_wire| !kept_sinks.contains(sink_wire));
    let mut growth = match order {
        SinkOrder::Criticality if is_signal => {
            sinks.sort_by(|&a, &b| weights.of(b).0.total_cmp(&weights.of(a).0));
            TreeGrowth::DelayFromSource(delays_from_source(ctx, net, &sink_routes, &tree))
        }
        SinkOrder::Criticality => TreeGrowth::Free,
        SinkOrder::Nearest => {
            let (source_x, source_y) = chipdb.tile_xy(source_wire.tile());
            sinks.sort_by_key(|sink| {
                let (x, y) = chipdb.tile_xy(sink.tile());
                (x - source_x).abs() + (y - source_y).abs()
            });
            TreeGrowth::Free
        }
    };
    let bbox = compute_bbox(ctx, net, bb_margin);
    let table_box = table_box(ctx, net, bb_margin);
    let floor = || floor_penalty(&rivals.state.cfg);
    let mut field = is_signal.then(|| {
        let mut field = ForwardField::new(ctx, table_box, floor(), tables.field_settles);
        field.grow(ctx, tree.iter().map(|&wire| (wire, growth.delay(wire))));
        field
    });
    for sink_wire in sinks {
        if tree.contains(&sink_wire)
            || (!is_signal && source_wire_const_value(ctx, sink_wire) == const_val)
        {
            sink_routes.push(SinkRoute {
                sink_wire,
                pips: vec![],
            });
            continue;
        }
        let costs = NRouteCostModel {
            rivals,
            net,
            bbox,
            weight: weights.of(sink_wire),
            growth: &growth,
        };
        let path = if let Some(field) = &mut field {
            let table = tables.sinks.entry(sink_wire).or_insert_with(|| SinkTable {
                cost_to_go: CostToGo::new(ctx, sink_wire, table_box, floor()),
                spans_device: false,
            });
            route_signal_sink(ctx, &tree, &costs, field, table)
        } else {
            let sink = (sink_wire, const_val);
            route_constant_sink(ctx, &tree, &costs, sink, &mut tables.device_constants)
        };
        let pips = path.ok_or_else(|| RouterError::NoPath(ctx.net(net).name().to_owned()))?;
        tree.extend(path_wires(chipdb, &pips));
        growth.extend(ctx, &pips);
        if let Some(field) = &mut field {
            let path = path_wires(chipdb, &pips).map(|wire| (wire, growth.delay(wire)));
            field.grow(ctx, path);
        }
        sink_routes.push(SinkRoute { sink_wire, pips });
    }
    if let Some(field) = &field {
        tables.field_settles = field.settles();
    }
    Ok(RoutePlan {
        net,
        source_wire,
        sink_routes,
    })
}
