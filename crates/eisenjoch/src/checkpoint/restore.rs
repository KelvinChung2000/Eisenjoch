use std::hash::Hash;

use log::{debug, warn};
use rustc_hash::FxHashSet;

use super::save::fingerprint;
use super::types::{CellPlacement, Checkpoint, NetRoute};
use crate::chipdb::{BelId, PipId, WireId};
use crate::common::PlaceStrength;
use crate::context::Context;
use crate::netlist::{CellId, NetId};
use crate::router::net::bind_net_tree;

pub struct RestoreReport {
    pub cells_restored: usize,
    pub cells_skipped: usize,
    pub nets_restored: usize,
    pub nets_skipped: usize,
    pub cells_to_place: Vec<CellId>,
    pub nets_to_route: Vec<NetId>,
}

/// Restore placements and routes from a checkpoint into the context.
///
/// Matched cells are bound `Fixed`, so a normal place and route afterwards
/// skips them and the nets already routed.
pub fn restore(ctx: &mut Context, checkpoint: &Checkpoint) -> RestoreReport {
    let saved = &checkpoint.fingerprint;
    let current = fingerprint(ctx);
    let stale_cells = stale_names(&saved.cell_signatures, &current.cell_signatures, |cell| {
        &cell.name
    });
    let stale_nets = stale_names(&saved.net_signatures, &current.net_signatures, |net| {
        &net.name
    });

    let mut restored_cells: FxHashSet<CellId> = FxHashSet::default();
    for placement in &checkpoint.placements {
        if !stale_cells.contains(placement.cell_name.as_str()) {
            restored_cells.extend(restore_cell(ctx, placement));
        }
    }

    let mut nets_restored = 0;
    let mut nets_with_unrestored_cells: FxHashSet<NetId> = FxHashSet::default();
    for route in &checkpoint.routes {
        if stale_nets.contains(route.net_name.as_str()) {
            continue;
        }
        let name = ctx.id_pool.intern(&route.net_name);
        let Some(net) = ctx.design.net_by_name(name) else {
            continue;
        };
        if !pins_restored(ctx, net, &restored_cells) {
            nets_with_unrestored_cells.insert(net);
        } else if restore_route(ctx, net, route) {
            nets_restored += 1;
        }
    }

    let report = RestoreReport {
        cells_restored: restored_cells.len(),
        cells_skipped: checkpoint.placements.len() - restored_cells.len(),
        nets_restored,
        nets_skipped: checkpoint.routes.len() - nets_restored,
        cells_to_place: ctx
            .design
            .iter_alive_cells()
            .filter(|(_, cell)| !cell.is_placed())
            .map(|(id, _)| id)
            .collect(),
        nets_to_route: ctx
            .design
            .iter_alive_nets()
            .filter(|(_, net)| net.has_driver() && net.num_users() > 0)
            .filter(|(id, net)| net.wires.is_empty() || nets_with_unrestored_cells.contains(id))
            .map(|(id, _)| id)
            .collect(),
    };
    debug!(
        "Checkpoint restore: {} cells restored, {} skipped, {} nets restored, {} skipped",
        report.cells_restored, report.cells_skipped, report.nets_restored, report.nets_skipped
    );
    debug!(
        "Checkpoint restore: {} cells to place, {} nets to route",
        report.cells_to_place.len(),
        report.nets_to_route.len()
    );
    report
}

/// Names whose saved signature the current design no longer has.
fn stale_names<'a, T: Eq + Hash>(
    saved: &'a [T],
    current: &[T],
    name_of: fn(&T) -> &String,
) -> FxHashSet<&'a str> {
    let current: FxHashSet<&T> = current.iter().collect();
    saved
        .iter()
        .filter(|signature| !current.contains(signature))
        .map(|signature| name_of(signature).as_str())
        .collect()
}

fn restore_cell(ctx: &mut Context, placement: &CellPlacement) -> Option<CellId> {
    let name = ctx.id_pool.intern(&placement.cell_name);
    let cell = ctx.design.cell_by_name(name)?;
    let bel = BelId::new(placement.bel_tile, placement.bel_index);
    let bound = bel.is_valid()
        && ctx.bel(bel).is_available()
        && ctx.bind_bel(bel, cell, PlaceStrength::Fixed);
    bound.then_some(cell)
}

fn pins_restored(ctx: &Context, net: NetId, restored: &FxHashSet<CellId>) -> bool {
    let net = ctx.net(net);
    net.driver().is_none_or(|pin| restored.contains(&pin.cell))
        && net
            .users()
            .iter()
            .filter(|user| user.is_valid())
            .all(|user| restored.contains(&user.cell))
}

fn restore_route(ctx: &mut Context, net: NetId, route: &NetRoute) -> bool {
    let source = ctx
        .chipdb()
        .canonical_wire(WireId::new(route.source_wire_tile, route.source_wire_index));
    if !source.is_valid() {
        return false;
    }
    let pips = route
        .pips
        .iter()
        .map(|&(tile, index)| PipId::new(tile, index));
    if let Err(error) = bind_net_tree(ctx, net, source, pips) {
        warn!(
            "Checkpoint restore: dropped the saved route of net {}, which is routed again: {error}",
            route.net_name
        );
        return false;
    }
    true
}
