//! Rank sites on the nearest candidate tile by local connectivity and competition for routing
//! nodes one programmable switch away from each connected BEL pin.

use super::common::{bound_cells, PinOwnership};
use super::sorted::Candidate;
use crate::chipdb::{BelId, DeviceMap, Direction, EveryArc, PipArc, WireId};
use crate::context::Context;
use crate::netlist::{CellId, CellPin, NetId};
use rustc_hash::FxHashMap;

/// Compare short physical paths between two pins. Beyond two programmable
/// switches the global route matters more than this local lookahead.
fn local_hops(
    ctx: &Context,
    ownership: &PinOwnership,
    net: NetId,
    from: WireId,
    to: WireId,
) -> u32 {
    let graph = ctx.chipdb().routing_graph();
    if from == to {
        return 0;
    }
    let downhill: Vec<WireId> = graph
        .expand(Direction::Downhill, graph.node(from), &EveryArc)
        .map(|arc| graph.wire(arc.node))
        .filter(|&wire| {
            let node = ctx.chipdb().canonical_wire(wire);
            ownership.owner(node).is_none_or(|owner| owner == net)
        })
        .collect();
    if downhill.contains(&to) {
        return 1;
    }
    let meets = |arc: PipArc| downhill.contains(&graph.wire(arc.node));
    let mut uphill = graph.expand(Direction::Uphill, graph.node(to), &EveryArc);
    match uphill.any(meets) {
        true => 2,
        false => 3,
    }
}

fn rank_pin_access(
    ctx: &Context,
    ownership: &PinOwnership,
    cell: CellId,
    options: &mut [Candidate],
    demand: &AccessDemand,
) {
    if options.len() < 2 {
        return;
    }
    let tile = options[0].0.tile();
    let mut neighbors = Vec::new();
    for (&port, data) in ctx.design.cell(cell).ports() {
        let Some(net_id) = data.net() else { continue };
        let net = ctx.net(net_id);
        let Some(driver) = net.driver_cell_port() else {
            continue;
        };
        let outgoing = driver == CellPin::new(cell, port);
        let mut record = |other: CellPin| {
            if !other.is_valid() {
                return;
            }
            let same_tile_bel = ctx.design.cell(other.cell).bel;
            if let Some(bel) = same_tile_bel.filter(|bel| bel.tile() == tile) {
                if let Some(w) = ctx.bel(bel).pin_wire(other.port) {
                    neighbors.push((port, net_id, outgoing, w.id()));
                }
            }
        };
        if outgoing {
            for &user in net.users() {
                record(user);
            }
        } else {
            record(driver);
        }
    }
    options.sort_by_cached_key(|&(bel, _)| {
        let hops = neighbors
            .iter()
            .map(|&(port, net, outgoing, other)| {
                let Some(pin) = ctx.bel(bel).pin_wire(port) else {
                    return 4u64;
                };
                let (from, to) = if outgoing {
                    (pin.id(), other)
                } else {
                    (other, pin.id())
                };
                u64::from(local_hops(ctx, ownership, net, from, to))
            })
            .sum::<u64>();
        (hops, demand.cost(ctx, cell, bel).to_bits())
    });
}

/// Expected contention at the first switch outside each placed pin. A pin
/// distributes one unit across its distinct access wires. A net may share
/// a wire between branches, so retain its largest claim on that wire.
#[derive(Default)]
pub(super) struct AccessDemand {
    total: DeviceMap<WireId, f64>,
    by_net: FxHashMap<(WireId, NetId), f64>,
}

impl AccessDemand {
    pub(super) fn of_bound_cells(ctx: &Context) -> Self {
        let mut demand = Self::default();
        for (cell, bel) in bound_cells(ctx) {
            demand.record(ctx, cell, bel);
        }
        demand
    }

    fn visit(ctx: &Context, cell: CellId, bel: BelId, mut visit: impl FnMut(WireId, NetId, f64)) {
        let graph = ctx.chipdb().routing_graph();
        let mut choices = Vec::new();
        for (&port, data) in ctx.design.cell(cell).ports() {
            let Some(net) = data.net() else { continue };
            let Some(driver) = ctx.net(net).driver_cell_port() else {
                continue;
            };
            if ctx.net(net).num_users() == 0 {
                continue;
            }
            let Some(pin) = ctx.bel(bel).pin_wire(port) else {
                continue;
            };
            choices.clear();
            let direction = match driver == CellPin::new(cell, port) {
                true => Direction::Downhill,
                false => Direction::Uphill,
            };
            let arcs = graph.expand(direction, graph.node(pin.id()), &EveryArc);
            choices.extend(arcs.map(|arc| graph.wire(arc.node)));
            choices.sort_unstable_by_key(|w| (w.tile(), w.index()));
            choices.dedup();
            let share = 1.0 / choices.len().max(1) as f64;
            for &wire in &choices {
                visit(wire, net, share);
            }
        }
    }

    pub(super) fn record_all(&mut self, ctx: &Context, bound: &[(CellId, BelId)]) {
        for &(cell, bel) in bound {
            self.record(ctx, cell, bel);
        }
    }

    fn record(&mut self, ctx: &Context, cell: CellId, bel: BelId) {
        Self::visit(ctx, cell, bel, |wire, net, share| {
            let own = self.by_net.entry((wire, net)).or_default();
            if share > *own {
                *self.total.entry(wire).or_default() += share - *own;
                *own = share;
            }
        });
    }

    fn cost(&self, ctx: &Context, cell: CellId, bel: BelId) -> f64 {
        let mut cost = 0.0;
        Self::visit(ctx, cell, bel, |wire, net, share| {
            let own = self.by_net.get(&(wire, net)).copied().unwrap_or_default();
            let total = self.total.get(&wire).copied().unwrap_or_default();
            cost += (share - own).max(0.0) * (total - own);
        });
        cost
    }

    /// Takes the candidates on the first candidate's tile and ranks them. Leaves the
    /// other tiles alone, because first-switch pressure cannot price the traffic
    /// between tiles that a move to another tile creates.
    pub(super) fn rank_nearest_tile(
        &self,
        ctx: &Context,
        ownership: &PinOwnership,
        cell: CellId,
        candidates: &mut std::iter::Peekable<impl Iterator<Item = Candidate>>,
    ) -> Vec<Candidate> {
        let Some(&(first, _)) = candidates.peek() else {
            return Vec::new();
        };
        let same_tile = |(bel, _): &Candidate| bel.tile() == first.tile();
        let mut nearby: Vec<Candidate> =
            std::iter::from_fn(|| candidates.next_if(same_tile)).collect();
        rank_pin_access(ctx, ownership, cell, &mut nearby, self);
        nearby
    }
}
