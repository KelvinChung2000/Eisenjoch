//! Placement feasibility: can each net still reach all its sinks through some
//! path that avoids other nets' claimed BEL pin wires? A sink is reported
//! unreached only when a search drains; budget exits count as inconclusive.

use crate::chipdb::WireId;
use crate::common::DelayT;
use crate::context::{Context, LutPorts};
use crate::metrics::BoundingBox;
use crate::netlist::{CellPin, NetId};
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
pub struct UnreachedSink {
    pub user_index: usize,
    pub sink_wire: WireId,
    pub exit: AStarExit,
    pub visited: usize,
}

#[derive(Debug, Clone)]
pub struct InfeasibleNet {
    pub net_id: NetId,
    pub driver_wire: WireId,
    pub unreached: Vec<UnreachedSink>,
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

impl RoutabilityReport {
    pub fn is_feasible(&self) -> bool {
        self.infeasible.is_empty()
    }
}

/// Packer constant nets use local tieoffs, not fabric. Clock nets cannot be
/// identified from the netlist, so they are kept and may end inconclusive.
fn should_skip_net(ctx: &Context, net_id: NetId) -> bool {
    let net_name = ctx.name_of(ctx.design.net(net_id).name);
    net_name == "$PACKER_GND_NET" || net_name == "$PACKER_VCC_NET"
}

/// Every placed cell's BEL pin wire, mapped to its net. Wires are canonical,
/// so one entry covers the pin's whole node.
pub struct PinOwnership {
    map: FxHashMap<WireId, NetId>,
}

impl PinOwnership {
    pub fn build(ctx: &Context) -> Self {
        let mut map: FxHashMap<WireId, NetId> = FxHashMap::default();
        let bound: Vec<(crate::netlist::CellId, crate::chipdb::BelId)> = ctx
            .design
            .iter_alive_cells()
            .filter_map(|(cid, cell)| cell.bel.map(|b| (cid, b)))
            .collect();
        let lut = LutPorts::of(ctx);
        for (cid, bel) in bound {
            for (w, net) in
                crate::placer::legalize::common::cell_pin_wires(ctx, lut.as_ref(), cid, bel)
            {
                map.insert(ctx.chipdb().canonical_wire(w), net);
            }
        }
        Self { map }
    }

    #[inline]
    pub fn owner(&self, w: WireId) -> Option<NetId> {
        self.map.get(&w).copied()
    }
}

/// Without `use_heuristic` the search runs as Dijkstra.
struct ReachabilityModel<'a> {
    ownership: &'a PinOwnership,
    own_net: NetId,
    bbox: [BoundingBox; 1],
    use_heuristic: bool,
}

impl<'a> PathCostModel for ReachabilityModel<'a> {
    #[inline]
    fn pip_cost(&self, _ctx: &Context, _pip: crate::chipdb::PipId) -> DelayT {
        1
    }

    #[inline]
    fn heuristic(&self, ctx: &Context, wire: WireId, dst: WireId) -> PathCost {
        if !self.use_heuristic {
            return 0;
        }
        let chipdb = ctx.chipdb();
        let (wx, wy) = chipdb.tile_xy(wire.tile());
        let (dx, dy) = chipdb.tile_xy(dst.tile());
        PathCost::from((wx - dx).abs() + (wy - dy).abs())
    }

    #[inline]
    fn is_blocked(&self, _ctx: &Context, wire: WireId) -> bool {
        match self.ownership.owner(wire) {
            Some(owner) => owner != self.own_net,
            None => false,
        }
    }

    #[inline]
    fn bboxes(&self) -> &[BoundingBox] {
        &self.bbox
    }
}

#[inline]
fn bbox_visit_limit(
    xmin: i32,
    xmax: i32,
    ymin: i32,
    ymax: i32,
    per_tile: usize,
    floor: usize,
) -> usize {
    let bbox_w = (xmax - xmin + 1).max(1) as usize;
    let bbox_h = (ymax - ymin + 1).max(1) as usize;
    bbox_w
        .saturating_mul(bbox_h)
        .saturating_mul(per_tile)
        .max(floor)
}

fn collect_checkable_nets(ctx: &Context) -> (Vec<NetId>, usize) {
    let mut net_ids: Vec<NetId> = Vec::new();
    let mut n_skipped = 0usize;
    for (id, net) in ctx.design.iter_alive_nets() {
        if !net.has_driver() || net.num_users() == 0 {
            continue;
        }
        if should_skip_net(ctx, id) {
            n_skipped += 1;
            continue;
        }
        net_ids.push(id);
    }
    (net_ids, n_skipped)
}

/// One A* per (driver, sink) in a tight bbox: slower than
/// [`check_routability_global`], but more precise.
pub fn check_routability(ctx: &Context) -> RoutabilityReport {
    let t = std::time::Instant::now();
    let ownership = PinOwnership::build(ctx);
    let (net_ids, n_skipped) = collect_checkable_nets(ctx);

    let n_checked = net_ids.len();
    let pair_counter = std::sync::atomic::AtomicUsize::new(0);
    let inconclusive_counter = std::sync::atomic::AtomicUsize::new(0);

    let infeasible: Vec<InfeasibleNet> = net_ids
        .par_iter()
        .filter_map(|&net_id| {
            check_net_perpair(
                ctx,
                net_id,
                &ownership,
                &pair_counter,
                &inconclusive_counter,
            )
        })
        .collect();

    RoutabilityReport {
        infeasible,
        elapsed_ms: t.elapsed().as_secs_f64() * 1000.0,
        n_checked,
        n_pairs: pair_counter.load(std::sync::atomic::Ordering::Relaxed),
        n_skipped,
        n_inconclusive: inconclusive_counter.load(std::sync::atomic::Ordering::Relaxed),
    }
}

/// One multi-target search per net in the union bbox of its pins: a fast
/// coarse filter.
pub fn check_routability_global(ctx: &Context) -> RoutabilityReport {
    let t = std::time::Instant::now();
    let ownership = PinOwnership::build(ctx);
    let (net_ids, n_skipped) = collect_checkable_nets(ctx);

    let n_checked = net_ids.len();
    let inconclusive_counter = std::sync::atomic::AtomicUsize::new(0);

    let infeasible: Vec<InfeasibleNet> = net_ids
        .par_iter()
        .filter_map(|&net_id| check_net_global(ctx, net_id, &ownership, &inconclusive_counter))
        .collect();

    RoutabilityReport {
        infeasible,
        elapsed_ms: t.elapsed().as_secs_f64() * 1000.0,
        n_checked,
        n_pairs: 0,
        n_skipped,
        n_inconclusive: inconclusive_counter.load(std::sync::atomic::Ordering::Relaxed),
    }
}

fn cell_pin_wire(ctx: &Context, pin: CellPin) -> Option<WireId> {
    let cell = ctx.cell(pin.cell);
    let bel = cell.bel()?;
    bel.pin_wire(pin.port).map(|w| w.id())
}

fn collect_sinks(ctx: &Context, net_id: NetId) -> (Option<WireId>, Vec<(WireId, usize)>) {
    let net = ctx.net(net_id);
    let driver = match net.driver() {
        Some(d) => d,
        None => return (None, Vec::new()),
    };
    let src_wire = match cell_pin_wire(ctx, driver) {
        Some(w) => w,
        None => return (None, Vec::new()),
    };

    let mut sinks: Vec<(WireId, usize)> = Vec::new();
    for (i, user) in net.users().iter().enumerate() {
        if !user.is_valid() {
            continue;
        }
        if let Some(w) = cell_pin_wire(ctx, *user) {
            sinks.push((w, i));
        }
    }
    (Some(src_wire), sinks)
}

fn check_net_perpair(
    ctx: &Context,
    net_id: NetId,
    ownership: &PinOwnership,
    pair_counter: &std::sync::atomic::AtomicUsize,
    inconclusive_counter: &std::sync::atomic::AtomicUsize,
) -> Option<InfeasibleNet> {
    let (src_wire, sinks) = collect_sinks(ctx, net_id);
    let src_wire = src_wire?;
    if sinks.is_empty() {
        return None;
    }

    let chipdb = ctx.chipdb();
    let (sx, sy) = chipdb.tile_xy(src_wire.tile());
    let mut src_set: FxHashSet<WireId> = FxHashSet::default();
    src_set.insert(src_wire);

    let mut unreached: Vec<UnreachedSink> = Vec::new();
    let mut had_inconclusive = false;
    for &(sink_wire, user_idx) in &sinks {
        pair_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        let (tx, ty) = chipdb.tile_xy(sink_wire.tile());
        let manhattan = (sx - tx).abs() + (sy - ty).abs();
        let halo = PERPAIR_HALO_FLOOR.max(manhattan / PERPAIR_HALO_DIVISOR);
        let xmin = sx.min(tx) - halo;
        let xmax = sx.max(tx) + halo;
        let ymin = sy.min(ty) - halo;
        let ymax = sy.max(ty) + halo;
        let visit_limit = bbox_visit_limit(
            xmin,
            xmax,
            ymin,
            ymax,
            VISIT_PER_TILE_PERPAIR,
            PERPAIR_VISIT_FLOOR,
        );

        let model = ReachabilityModel {
            ownership,
            own_net: net_id,
            bbox: [BoundingBox {
                x0: xmin,
                y0: ymin,
                x1: xmax,
                y1: ymax,
            }],
            use_heuristic: true,
        };

        let opts = AStarOptions {
            visit_limit: VisitBudget::Limit(visit_limit),
            exhaustive: false,
            retain_trace: false,
            stop_on_first_touch: true,
        };

        let res = astar_search(ctx, &model, &src_set, sink_wire, &opts);
        match res.trace.exit {
            AStarExit::Reached => {}
            AStarExit::HeapDrained => {
                unreached.push(UnreachedSink {
                    user_index: user_idx,
                    sink_wire,
                    exit: res.trace.exit,
                    visited: res.trace.visit_count,
                });
            }
            AStarExit::VisitLimit => {
                had_inconclusive = true;
            }
        }
    }

    if had_inconclusive {
        inconclusive_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    if unreached.is_empty() {
        None
    } else {
        Some(InfeasibleNet {
            net_id,
            driver_wire: src_wire,
            unreached,
        })
    }
}

fn check_net_global(
    ctx: &Context,
    net_id: NetId,
    ownership: &PinOwnership,
    inconclusive_counter: &std::sync::atomic::AtomicUsize,
) -> Option<InfeasibleNet> {
    let (src_wire, sinks) = collect_sinks(ctx, net_id);
    let src_wire = src_wire?;
    if sinks.is_empty() {
        return None;
    }

    let chipdb = ctx.chipdb();
    let (sx, sy) = chipdb.tile_xy(src_wire.tile());
    let mut xmin = sx;
    let mut xmax = sx;
    let mut ymin = sy;
    let mut ymax = sy;
    for &(sink_wire, _) in &sinks {
        let (tx, ty) = chipdb.tile_xy(sink_wire.tile());
        xmin = xmin.min(tx);
        xmax = xmax.max(tx);
        ymin = ymin.min(ty);
        ymax = ymax.max(ty);
    }
    xmin -= GLOBAL_HALO;
    xmax += GLOBAL_HALO;
    ymin -= GLOBAL_HALO;
    ymax += GLOBAL_HALO;

    let bbox_w = (xmax - xmin + 1).max(1) as usize;
    let bbox_h = (ymax - ymin + 1).max(1) as usize;
    let bbox_area = bbox_w.saturating_mul(bbox_h);
    if bbox_area > MAX_GLOBAL_BBOX_TILES {
        inconclusive_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return None;
    }

    let visit_limit = bbox_visit_limit(
        xmin,
        xmax,
        ymin,
        ymax,
        VISIT_PER_TILE_GLOBAL,
        GLOBAL_VISIT_FLOOR,
    );
    let bbox = BoundingBox {
        x0: xmin,
        y0: ymin,
        x1: xmax,
        y1: ymax,
    };

    let result = multi_target_search(ctx, src_wire, &sinks, &bbox, ownership, net_id, visit_limit);

    if crate::env::flag("EISENJOCH_OT_GLOBAL_BBOX_HIST") {
        eprintln!(
            "global-result: net={:?} area={} reached={}/{} visited={} drained={}",
            net_id,
            bbox_area,
            result.reached_count,
            sinks.len(),
            result.visit_count,
            result.drained,
        );
    }

    if !result.drained {
        inconclusive_counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        return None;
    }

    let mut unreached: Vec<UnreachedSink> = Vec::new();
    for &(sink_wire, user_idx) in &sinks {
        if !result.reached.contains(&sink_wire) {
            unreached.push(UnreachedSink {
                user_index: user_idx,
                sink_wire,
                exit: AStarExit::HeapDrained,
                visited: result.visit_count,
            });
        }
    }

    if unreached.is_empty() {
        None
    } else {
        Some(InfeasibleNet {
            net_id,
            driver_wire: src_wire,
            unreached,
        })
    }
}

struct MultiSearchResult {
    reached: FxHashSet<WireId>,
    reached_count: usize,
    visit_count: usize,
    drained: bool,
}

/// Multi-target A* from `src`, stopping when every sink is reached, the heap
/// drains, or `visit_limit` pops are made.
///
/// Unlike `router::search::astar`, the bbox also filters node peers, so one
/// chip-spanning node (a clock spine) cannot flood the search. The heuristic,
/// manhattan distance to the nearest remaining sink, is admissible because
/// every pip costs at least 1.
fn multi_target_search(
    ctx: &Context,
    src: WireId,
    sinks: &[(WireId, usize)],
    bbox: &BoundingBox,
    ownership: &PinOwnership,
    own_net: NetId,
    visit_limit: usize,
) -> MultiSearchResult {
    let chipdb = ctx.chipdb();

    let mut remaining: FxHashSet<WireId> = sinks.iter().map(|&(w, _)| w).collect();
    let mut reached: FxHashSet<WireId> = FxHashSet::default();
    let mut best_cost: FxHashMap<WireId, i32> = FxHashMap::default();
    let mut nodes_expanded: FxHashSet<WireId> = FxHashSet::default();
    let mut heap: BinaryHeap<GlobalEntry> = BinaryHeap::new();

    let sink_xy: Vec<(WireId, i32, i32)> = sinks
        .iter()
        .map(|&(w, _)| {
            let (x, y) = chipdb.tile_xy(w.tile());
            (w, x, y)
        })
        .collect();

    let heuristic = |at: i32, remaining: &FxHashSet<WireId>| -> i32 {
        if remaining.is_empty() {
            return 0;
        }
        let (wx, wy) = chipdb.tile_xy(at);
        sink_xy
            .iter()
            .filter(|(s, _, _)| remaining.contains(s))
            .map(|(_, sx, sy)| (wx - sx).abs() + (wy - sy).abs())
            .min()
            .unwrap_or(0)
    };

    // Driver and sink pin wires can share a node.
    let mark_reached =
        |wire: WireId, remaining: &mut FxHashSet<WireId>, reached: &mut FxHashSet<WireId>| {
            if remaining.remove(&wire) {
                reached.insert(wire);
            }
        };

    best_cost.insert(src, 0);
    mark_reached(src, &mut remaining, &mut reached);
    let h0 = heuristic(src.tile(), &remaining);
    heap.push(GlobalEntry {
        wire: src,
        cost: 0,
        estimate: h0,
    });

    let mut visit_count = 0usize;
    let mut drained = true;

    while let Some(GlobalEntry { wire, cost, .. }) = heap.pop() {
        visit_count += 1;
        if visit_count > visit_limit {
            drained = false;
            break;
        }
        if remaining.is_empty() {
            break;
        }

        if let Some(&prev) = best_cost.get(&wire) {
            if cost > prev {
                continue;
            }
        }

        // Canonical wires: reaching a node reaches every member, so expand once.
        if !nodes_expanded.insert(wire) {
            continue;
        }
        mark_reached(wire, &mut remaining, &mut reached);
        if remaining.is_empty() {
            break;
        }

        chipdb.pips_downhill_cb(wire, |pip| {
            let (px, py) = chipdb.tile_xy(pip.tile());
            if !bbox.contains(px, py) {
                return;
            }
            let next = chipdb.pip_dst_wire(pip);
            if let Some(owner) = ownership.owner(next) {
                if owner != own_net {
                    return;
                }
            }
            let new_cost = cost + 1;
            let prev = best_cost.get(&next).copied().unwrap_or(i32::MAX);
            if new_cost >= prev {
                return;
            }
            best_cost.insert(next, new_cost);
            // From the pip's tile, which can be far from the node's root.
            let h = heuristic(pip.tile(), &remaining);
            heap.push(GlobalEntry {
                wire: next,
                cost: new_cost,
                estimate: new_cost + h,
            });
        });
    }

    let reached_count = reached.len();
    MultiSearchResult {
        reached,
        reached_count,
        visit_count,
        drained,
    }
}
