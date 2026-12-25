//! Placement feasibility: can each net still reach all its sinks through some
//! path that avoids other nets' claimed BEL pin wires? A sink is reported
//! unreached only when a search drains; budget exits count as inconclusive.

use crate::chipdb::{PipArc, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::metrics::BoundingBox;
use crate::netlist::NetId;
use crate::placer::analytic::NetFilter;
use crate::placer::legalize::common::PinOwnership;
use crate::router::search::astar::{
    astar_search, AStarExit, AStarOptions, PathCost, PathCostModel, VisitBudget,
};
use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use std::cmp::Ordering;
use std::collections::BinaryHeap;

#[derive(Clone, Copy)]
struct GlobalEntry {
    wire: WireId,
    cost: i32,
    estimate: i32,
}
impl PartialEq for GlobalEntry {
    fn eq(&self, other: &Self) -> bool {
        self.estimate == other.estimate
    }
}
impl Eq for GlobalEntry {}
impl PartialOrd for GlobalEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for GlobalEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .estimate
            .cmp(&self.estimate)
            .then_with(|| other.cost.cmp(&self.cost))
    }
}

/// Minimum halo in tiles around the per-pair bbox.
const PERPAIR_HALO_FLOOR: i32 = 12;
/// Long routes get more detour room without bloating short searches.
const PERPAIR_HALO_DIVISOR: i32 = 16;
/// Smaller than the per-pair halo: the union bbox is already wider.
const GLOBAL_HALO: i32 = 8;
/// Small nets are dominated by graph branching, not bbox area.
const PERPAIR_VISIT_FLOOR: usize = 50_000;
const GLOBAL_VISIT_FLOOR: usize = 30_000;
/// Visits per bbox tile; the manhattan heuristic keeps per-pair search focused.
const VISIT_PER_TILE_PERPAIR: usize = 4;
/// Visits per bbox tile; tiles hold dozens of wires, so draining needs a large multiplier.
const VISIT_PER_TILE_GLOBAL: usize = 64;
/// Larger union bboxes are inconclusive in the global pass; the per-pair pass handles them.
const MAX_GLOBAL_BBOX_TILES: usize = 25_000;

#[derive(Debug, Clone)]
pub struct InfeasibleNet {
    pub net_id: NetId,
    pub driver_wire: WireId,
    pub unreached: Vec<WireId>,
}

#[derive(Debug, Default)]
pub struct RoutabilityReport {
    pub infeasible: Vec<InfeasibleNet>,
    pub elapsed_ms: f64,
    pub n_checked: usize,
    /// Per-pair mode only.
    pub n_pairs: usize,
    pub n_skipped: usize,
    /// Nets whose search hit its visit budget; not counted as infeasible.
    pub n_inconclusive: usize,
}

struct NetPins {
    net: NetId,
    driver: WireId,
    sinks: Vec<WireId>,
}

impl NetPins {
    /// `None` unless the driver and at least one sink are placed.
    fn of(ctx: &Context, net_id: NetId) -> Option<Self> {
        let net = ctx.net(net_id);
        let users = net.users().iter().filter(|user| user.is_valid());
        let sinks: Vec<WireId> = users
            .filter_map(|&user| ctx.cell_pin_wire(user).ok())
            .collect();
        let driver = ctx.cell_pin_wire(net.driver()?).ok()?;
        (!sinks.is_empty()).then_some(Self {
            net: net_id,
            driver,
            sinks,
        })
    }
}

#[derive(Default)]
struct NetVerdict {
    unreached: Vec<WireId>,
    inconclusive: bool,
}

struct ReachabilityModel<'a> {
    ownership: &'a PinOwnership,
    own_net: NetId,
    bbox: [BoundingBox; 1],
}

impl PathCostModel for ReachabilityModel<'_> {
    #[inline]
    fn pip_cost(&self, _ctx: &Context, _arc: &PipArc) -> DelayT {
        1
    }

    #[inline]
    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        let chipdb = ctx.chipdb();
        let (wx, wy) = chipdb.tile_xy(wire.tile());
        let (dx, dy) = chipdb.tile_xy(dst.tile());
        PathCost::from((wx - dx).abs() + (wy - dy).abs())
    }

    #[inline]
    fn is_blocked(&self, _ctx: &Context, wire: WireId) -> bool {
        self.ownership
            .owner(wire)
            .is_some_and(|owner| owner != self.own_net)
    }

    #[inline]
    fn bboxes(&self) -> &[BoundingBox] {
        &self.bbox
    }
}

fn halo_box(ctx: &Context, wires: impl Iterator<Item = WireId>, halo: i32) -> BoundingBox {
    let empty = (i32::MAX, i32::MAX, i32::MIN, i32::MIN);
    let (x0, y0, x1, y1) = wires.fold(empty, |(x0, y0, x1, y1), wire| {
        let (x, y) = ctx.chipdb().tile_xy(wire.tile());
        (x0.min(x), y0.min(y), x1.max(x), y1.max(y))
    });
    BoundingBox {
        x0: x0 - halo,
        y0: y0 - halo,
        x1: x1 + halo,
        y1: y1 + halo,
    }
}

fn tiles_in(bbox: &BoundingBox) -> usize {
    let width = (bbox.x1 - bbox.x0 + 1).max(1) as usize;
    let height = (bbox.y1 - bbox.y0 + 1).max(1) as usize;
    width.saturating_mul(height)
}

/// Packer constant nets are skipped, because they use local tieoffs, not fabric. Clock
/// nets cannot be identified from the netlist, so they are kept and may end inconclusive.
fn check_nets(
    ctx: &Context,
    check: impl Fn(&PinOwnership, &NetPins) -> NetVerdict + Sync,
) -> RoutabilityReport {
    let started = std::time::Instant::now();
    let ownership = PinOwnership::of_bound_cells(ctx);
    let filter = NetFilter::default();
    let (skipped, nets): (Vec<NetId>, Vec<NetId>) = ctx
        .design
        .iter_alive_nets()
        .filter(|(_, net)| net.has_driver() && net.num_users() > 0)
        .map(|(id, _)| id)
        .partition(|&id| filter.should_skip(ctx, id));

    let verdicts: Vec<(NetPins, NetVerdict)> = nets
        .par_iter()
        .filter_map(|&net| {
            let pins = NetPins::of(ctx, net)?;
            let verdict = check(&ownership, &pins);
            Some((pins, verdict))
        })
        .collect();

    let mut report = RoutabilityReport {
        n_checked: nets.len(),
        n_skipped: skipped.len(),
        ..RoutabilityReport::default()
    };
    for (pins, verdict) in verdicts {
        report.n_pairs += pins.sinks.len();
        report.n_inconclusive += usize::from(verdict.inconclusive);
        if !verdict.unreached.is_empty() {
            report.infeasible.push(InfeasibleNet {
                net_id: pins.net,
                driver_wire: pins.driver,
                unreached: verdict.unreached,
            });
        }
    }
    report.elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
    report
}

/// One A* per (driver, sink) in a tight bbox: slower than
/// [`check_routability_global`], but more precise.
pub fn check_routability(ctx: &Context) -> RoutabilityReport {
    check_nets(ctx, |ownership, pins| {
        check_net_perpair(ctx, ownership, pins)
    })
}

/// One multi-target search per net in the union bbox of its pins: a fast
/// coarse filter.
pub fn check_routability_global(ctx: &Context) -> RoutabilityReport {
    RoutabilityReport {
        n_pairs: 0,
        ..check_nets(ctx, |ownership, pins| {
            check_net_global(ctx, ownership, pins)
        })
    }
}

fn check_net_perpair(ctx: &Context, ownership: &PinOwnership, pins: &NetPins) -> NetVerdict {
    let sources = FxHashSet::from_iter([pins.driver]);
    let (sx, sy) = ctx.chipdb().tile_xy(pins.driver.tile());
    let mut verdict = NetVerdict::default();
    for &sink in &pins.sinks {
        let (tx, ty) = ctx.chipdb().tile_xy(sink.tile());
        let manhattan = (sx - tx).abs() + (sy - ty).abs();
        let halo = PERPAIR_HALO_FLOOR.max(manhattan / PERPAIR_HALO_DIVISOR);
        let bbox = halo_box(ctx, [pins.driver, sink].into_iter(), halo);
        let visit_limit = tiles_in(&bbox).saturating_mul(VISIT_PER_TILE_PERPAIR);

        let model = ReachabilityModel {
            ownership,
            own_net: pins.net,
            bbox: [bbox],
        };
        let options = AStarOptions {
            visit_limit: VisitBudget::Limit(visit_limit.max(PERPAIR_VISIT_FLOOR)),
            exhaustive: false,
            retain_trace: false,
            stop_on_first_touch: true,
        };
        match astar_search(ctx, &model, &sources, sink, &options)
            .trace
            .exit
        {
            AStarExit::Reached => {}
            AStarExit::HeapDrained => verdict.unreached.push(sink),
            AStarExit::VisitLimit => verdict.inconclusive = true,
        }
    }
    verdict
}

fn check_net_global(ctx: &Context, ownership: &PinOwnership, pins: &NetPins) -> NetVerdict {
    let inconclusive = NetVerdict {
        inconclusive: true,
        ..NetVerdict::default()
    };
    let wires = std::iter::once(pins.driver).chain(pins.sinks.iter().copied());
    let bbox = halo_box(ctx, wires, GLOBAL_HALO);
    let area = tiles_in(&bbox);
    if area > MAX_GLOBAL_BBOX_TILES {
        return inconclusive;
    }

    let visit_limit = (area * VISIT_PER_TILE_GLOBAL).max(GLOBAL_VISIT_FLOOR);
    let result = multi_target_search(ctx, ownership, pins, &bbox, visit_limit);
    let unreached: Vec<WireId> = pins
        .sinks
        .iter()
        .copied()
        .filter(|sink| result.unreached.contains(sink))
        .collect();
    if crate::env::flag("EISENJOCH_OT_GLOBAL_BBOX_HIST") {
        log::info!(
            "global-result: net={:?} area={area} reached={}/{} visited={} drained={}",
            pins.net,
            pins.sinks.len() - unreached.len(),
            pins.sinks.len(),
            result.visit_count,
            result.drained,
        );
    }
    if !result.drained {
        return inconclusive;
    }
    NetVerdict {
        unreached,
        inconclusive: false,
    }
}

struct MultiSearchResult {
    unreached: FxHashSet<WireId>,
    visit_count: usize,
    drained: bool,
}

/// Multi-target A* that stops when every sink is reached, the heap drains, or
/// `visit_limit` pops are made. The bbox also filters node peers, unlike in
/// `router::search::astar`, so a chip-spanning node cannot flood the search. The
/// heuristic, manhattan distance to the nearest remaining sink, is admissible because
/// every pip costs at least 1. It reads the pip's tile, which can be far from the node.
fn multi_target_search(
    ctx: &Context,
    ownership: &PinOwnership,
    pins: &NetPins,
    bbox: &BoundingBox,
    visit_limit: usize,
) -> MultiSearchResult {
    let chipdb = ctx.chipdb();
    let graph = chipdb.routing_graph();
    let sink_xy: Vec<(WireId, (i32, i32))> = pins
        .sinks
        .iter()
        .map(|&wire| (wire, chipdb.tile_xy(wire.tile())))
        .collect();
    let heuristic = |tile: i32, unreached: &FxHashSet<WireId>| -> i32 {
        let (wx, wy) = chipdb.tile_xy(tile);
        sink_xy
            .iter()
            .filter(|(sink, _)| unreached.contains(sink))
            .map(|(_, (sx, sy))| (wx - sx).abs() + (wy - sy).abs())
            .min()
            .unwrap_or(0)
    };

    let mut unreached: FxHashSet<WireId> = pins.sinks.iter().copied().collect();
    unreached.remove(&pins.driver);
    let mut best_cost = FxHashMap::from_iter([(pins.driver, 0)]);
    let mut expanded: FxHashSet<WireId> = FxHashSet::default();
    let mut heap = BinaryHeap::from([GlobalEntry {
        wire: pins.driver,
        cost: 0,
        estimate: heuristic(pins.driver.tile(), &unreached),
    }]);
    let mut visit_count = 0usize;
    let mut drained = true;

    while let Some(GlobalEntry { wire, cost, .. }) = heap.pop() {
        visit_count += 1;
        if visit_count > visit_limit {
            drained = false;
            break;
        }
        if unreached.is_empty() {
            break;
        }
        if cost > best_cost[&wire] || !expanded.insert(wire) {
            continue;
        }
        unreached.remove(&wire);
        if unreached.is_empty() {
            break;
        }

        for PipArc { pip, node, .. } in graph.downhill_of(wire) {
            let (px, py) = chipdb.tile_xy(pip.tile());
            if !bbox.contains(px, py) {
                continue;
            }
            let next = graph.wire(node);
            if ownership.owner(next).is_some_and(|owner| owner != pins.net) {
                continue;
            }
            let next_cost = cost + 1;
            if best_cost.get(&next).is_some_and(|&best| next_cost >= best) {
                continue;
            }
            best_cost.insert(next, next_cost);
            heap.push(GlobalEntry {
                wire: next,
                cost: next_cost,
                estimate: next_cost + heuristic(pip.tile(), &unreached),
            });
        }
    }

    MultiSearchResult {
        unreached,
        visit_count,
        drained,
    }
}
