//! Port of upstream `SAPlacer::place(refine = true)` (`common/place/placer1.cc`).
//! Unlike a cold anneal: small starting radius, near-zero temperature, and exit
//! after a single iteration without improvement.

use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;

use crate::chipdb::{BelId, Loc};
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::{CellId, NetId};
use crate::placer::init::is_lone_or_root;
use crate::placer::PlacerError;
use crate::sta::{
    DelayBounds, InterconnectModel, InterconnectStage, NetSink, StaSession, StaSessionError,
    NOTIONAL_CLASSLESS_PIPS,
};

use super::config::{RefineCfg, RefineDelays, RefineStats};
use super::cost::{CostModel, Staged};

const EXIT_TEMPERATURE: f64 = 1e-7;
const ACCEPT_COLLAPSE_RATIO: u64 = 5;
const GREEDY_TEMPERATURE: f64 = 1e-8;
/// Upstream draws until a BEL fits. This bound stops an empty window from hanging the placer.
const MAX_PICK_ATTEMPTS: usize = 64;

/// The placement must already be legal; cells bound above `STRONG` are pinned.
pub fn refine_placement(ctx: &mut Context, cfg: &RefineCfg) -> Result<RefineStats, PlacerError> {
    let (autoplaced, chain_roots) = movable_cells(ctx);
    let mut stats = RefineStats {
        autoplaced: autoplaced.len(),
        chain_basis: chain_roots.len(),
        ..RefineStats::default()
    };
    if autoplaced.is_empty() && chain_roots.is_empty() {
        return Ok(stats);
    }

    ctx.ensure_bel_buckets();
    let bels_by_type = candidate_lists(ctx, autoplaced.iter().chain(&chain_roots));
    let mut timing = match cfg.timing_driven {
        true => Some(RefineSta::build(ctx, cfg.delays)?),
        false => None,
    };
    let mut cost = CostModel::build(ctx);
    cost.refresh(ctx, timing.as_ref().map(|timing| &timing.sta), cfg);
    stats.wirelen_before = cost.wirelen;
    stats.timing.cost_before = cost.timing;
    stats.timing.critical_arcs = cost.critical_arcs();

    let mut schedule = Schedule {
        temp: cfg.temp,
        diameter: cfg.diameter,
        avg_wirelen: cost.wirelen,
    };
    let mut min_wirelen = cost.wirelen;
    let mut peak_accept = 0u64;
    for iter in 1.. {
        let mut n_move = 0u64;
        let mut n_accept = 0u64;
        for _ in 0..cfg.inner_iters {
            for &cell in &autoplaced {
                let bel =
                    random_bel_for_cell(ctx, &bels_by_type, cell, schedule.diameter, cfg, None);
                if let Some(target) = bel.filter(|&bel| Some(bel) != ctx.design.cell(cell).bel) {
                    n_move += 1;
                    let accepted =
                        try_swap_position(ctx, &mut cost, cfg, cell, target, schedule.temp);
                    n_accept += u64::from(accepted);
                }
            }
            for &root in &chain_roots {
                let root_bel = placed_bel(ctx, root);
                let base_z = Some(ctx.chipdb().bel_loc(root_bel).z);
                let bel =
                    random_bel_for_cell(ctx, &bels_by_type, root, schedule.diameter, cfg, base_z);
                if let Some(target) = bel.filter(|&bel| bel != root_bel) {
                    n_move += 1;
                    let accepted = try_swap_chain(ctx, &mut cost, cfg, root, target, schedule.temp);
                    n_accept += u64::from(accepted);
                }
            }
        }

        stats.moves_tried += n_move;
        stats.moves_accepted += n_accept;
        stats.iterations = iter;
        ctx.offer_live(crate::live::LiveProgress::bound("refine", Some(iter)))?;

        peak_accept = peak_accept.max(n_accept);
        let tail_stop = cfg.tail_gain.is_some_and(|gain| {
            stops_in_tail(n_accept, peak_accept, cost.wirelen, min_wirelen, gain)
        });
        let improved = cost.wirelen < min_wirelen;
        min_wirelen = min_wirelen.min(cost.wirelen);
        if (schedule.temp <= EXIT_TEMPERATURE && !improved) || tail_stop {
            break;
        }

        let accept_rate = match n_move {
            0 => 0.0,
            _ => n_accept as f64 / n_move as f64,
        };
        schedule.advance(ctx, cost.wirelen, accept_rate);
        if let Some(timing) = &mut timing {
            timing.update(ctx)?;
        }
        cost.refresh(ctx, timing.as_ref().map(|timing| &timing.sta), cfg);
    }

    stats.wirelen_after = cost.wirelen;
    stats.timing.cost_after = cost.timing;
    if crate::env::flag("EISENJOCH_LU_LUT6") {
        let lone_luts = crate::placer::lone_luts::move_lone_luts(ctx);
        log::info!("[refine] {stats:?} {lone_luts:?}");
    }
    Ok(stats)
}

/// Unclustered cells and cluster roots. Other cluster members move only with their root.
fn movable_cells(ctx: &Context) -> (Vec<CellId>, Vec<CellId>) {
    ctx.design
        .iter_alive_cells()
        .filter(|(_, cell)| cell.bel.is_some() && cell.bel_strength <= PlaceStrength::Strong)
        .filter(|&(id, _)| is_lone_or_root(ctx, id))
        .map(|(id, _)| id)
        .partition(|&id| ctx.design.cell(id).cluster.is_none())
}

struct Schedule {
    temp: f64,
    diameter: i32,
    avg_wirelen: i64,
}

impl Schedule {
    fn advance(&mut self, ctx: &Context, wirelen: i64, accept_rate: f64) {
        if wirelen < (95 * self.avg_wirelen) / 100 && wirelen > 0 {
            self.avg_wirelen = (8 * self.avg_wirelen + 2 * wirelen) / 10;
            return;
        }
        let max_diameter = ctx.chipdb().width().max(ctx.chipdb().height()).max(2);
        let next_diameter = f64::from(self.diameter) * (1.0 - 0.44 + accept_rate);
        self.diameter = ((next_diameter + 0.5) as i32).clamp(1, max_diameter);
        self.temp *= if accept_rate > 0.96 {
            0.5
        } else if accept_rate > 0.8 {
            0.9
        } else if accept_rate > 0.15 && self.diameter > 1 {
            0.95
        } else {
            0.8
        };
    }
}

/// True once the accept rate has collapsed, leaving greedy diameter-1 moves, and the
/// iteration ended less than `gain` of `best` below it.
fn stops_in_tail(n_accept: u64, peak_accept: u64, wirelen: i64, best: i64, gain: f64) -> bool {
    n_accept * ACCEPT_COLLAPSE_RATIO < peak_accept && wirelen as f64 > best as f64 * (1.0 - gain)
}

struct RefineSta {
    sta: StaSession,
    nets: Vec<NetId>,
    delays: RefineDelays,
}

impl RefineSta {
    fn build(ctx: &Context, delays: RefineDelays) -> Result<Self, StaSessionError> {
        let model = InterconnectModel::new(ctx, NOTIONAL_CLASSLESS_PIPS)?;
        let nets = ctx.design.iter_alive_nets().map(|(net, _)| net).collect();
        match delays {
            RefineDelays::ExactSearch => Ok(Self {
                sta: StaSession::build(ctx, model, InterconnectStage::Placed)?,
                nets,
                delays,
            }),
            RefineDelays::Predicted => {
                let sta = StaSession::build_ideal(ctx, model)?;
                let mut timing = Self { sta, nets, delays };
                timing.update(ctx)?;
                Ok(timing)
            }
        }
    }

    fn update(&mut self, ctx: &Context) -> Result<(), StaSessionError> {
        match self.delays {
            RefineDelays::ExactSearch => {
                self.sta
                    .update_nets(ctx, InterconnectStage::Placed, &self.nets)?;
            }
            RefineDelays::Predicted => {
                let delays = predicted_delays(ctx, &self.sta, &self.nets)?;
                self.sta.set_connection_delays(&delays)?;
            }
        }
        Ok(())
    }
}

/// Every timed connection at [`Context::predict_arc_delay`], the estimate the move cost
/// uses, as upstream `placer1` times with `predictArcDelay`.
fn predicted_delays(
    ctx: &Context,
    sta: &StaSession,
    nets: &[NetId],
) -> Result<Vec<(NetSink, DelayBounds)>, StaSessionError> {
    let mut delays = Vec::new();
    for &net in nets {
        let users = ctx.design.net(net).users();
        for user in sta.timed_users(net)? {
            let delay = ctx.predict_arc_delay(net, users[user as usize]);
            delays.push((
                NetSink { net, user },
                DelayBounds {
                    early_ps: delay,
                    late_ps: delay,
                },
            ));
        }
    }
    Ok(delays)
}

/// Bels within `diameter` of the cell, drawn uniformly, or any BEL of a type
/// rarer than `min_bels_for_grid_pick`, as upstream `FastBels` files every such
/// BEL under tile `(0, 0)`; `force_z` pins the sub-tile slot so a chain keeps its shape.
fn random_bel_for_cell(
    ctx: &mut Context,
    bels_by_type: &FxHashMap<IdString, Arc<[BelId]>>,
    cell: CellId,
    diameter: i32,
    cfg: &RefineCfg,
    force_z: Option<i32>,
) -> Option<BelId> {
    let info = ctx.design.cell(cell);
    let region = info.region;
    let bels = &bels_by_type[&info.cell_type];
    let curr = ctx.chipdb().bel_loc(info.bel?);
    let whole_fabric =
        cfg.min_bels_for_grid_pick >= 0 && (bels.len() as i32) < cfg.min_bels_for_grid_pick;

    for _ in 0..MAX_PICK_ATTEMPTS {
        let bucket = if whole_fabric {
            &bels[..]
        } else {
            let nx = ctx.rng_mut().rng_n(2 * diameter + 1) + (curr.x - diameter).max(0);
            let ny = ctx.rng_mut().rng_n(2 * diameter + 1) + (curr.y - diameter).max(0);
            ctx.bucket_grid(bels).at(nx, ny)
        };
        if bucket.is_empty() {
            continue;
        }
        let bel = bucket[ctx.rng_mut().rng_n(bucket.len() as i32) as usize];
        if force_z.is_none_or(|z| ctx.chipdb().bel_loc(bel).z == z)
            && region.is_none_or(|region| ctx.is_bel_in_region(bel, region))
        {
            return Some(bel);
        }
    }
    None
}

fn placed_bel(ctx: &Context, cell: CellId) -> BelId {
    ctx.design.cell(cell).bel.expect("the cell is placed")
}

/// Move one unclustered cell, swapping with whatever occupies the target. A swap
/// partner must itself be free to move alone.
fn try_swap_position(
    ctx: &mut Context,
    cost: &mut CostModel,
    cfg: &RefineCfg,
    cell: CellId,
    new_bel: BelId,
    temp: f64,
) -> bool {
    let old_bel = placed_bel(ctx, cell);
    let other = ctx.conflicting_bel_cell(new_bel);
    let accepts_type = |bel: BelId, cell: CellId| {
        ctx.bel(bel)
            .is_valid_for_cell_type(ctx.design.cell(cell).cell_type)
    };
    let partner_can_move = other.is_none_or(|other| {
        let info = ctx.design.cell(other);
        info.cluster.is_none()
            && info.bel_strength <= PlaceStrength::Weak
            && accepts_type(old_bel, other)
    });
    if !partner_can_move || !accepts_type(new_bel, cell) {
        return false;
    }

    let exchange = |ctx: &mut Context, from: BelId, to: BelId| {
        ctx.unbind_bel(from);
        if other.is_some() {
            ctx.unbind_bel(to);
        }
        ctx.bind_bel(to, cell, PlaceStrength::Weak);
        if let Some(other) = other {
            ctx.bind_bel(from, other, PlaceStrength::Weak);
        }
    };
    exchange(ctx, old_bel, new_bel);
    let both_ends_valid = ctx.is_bel_location_valid(new_bel) && ctx.is_bel_location_valid(old_bel);
    let moved: Vec<CellId> = std::iter::once(cell).chain(other).collect();
    let accepted = both_ends_valid && accept_and_commit(ctx, cost, cfg, &moved, temp);
    if !accepted {
        exchange(ctx, new_bel, old_bel);
    }
    accepted
}

/// Move a whole cluster to a new base, displacing occupants, recursively for
/// clustered ones.
fn try_swap_chain(
    ctx: &mut Context,
    cost: &mut CostModel,
    cfg: &RefineCfg,
    root: CellId,
    new_base: BelId,
    temp: f64,
) -> bool {
    let mut homes = Homes::default();
    let legal = move_chain(ctx, root, new_base, &mut homes).is_some()
        && homes.keys().all(|&cell| {
            let info = ctx.design.cell(cell);
            info.bel.is_some_and(|bel| {
                ctx.is_bel_location_valid(bel)
                    && info
                        .region
                        .is_none_or(|region| ctx.is_bel_in_region(bel, region))
            })
        });
    let disturbed: Vec<CellId> = homes.keys().copied().collect();
    let accepted = legal && accept_and_commit(ctx, cost, cfg, &disturbed, temp);
    if !accepted {
        for &cell in &disturbed {
            if let Some(bel) = ctx.design.cell(cell).bel {
                ctx.unbind_bel(bel);
            }
        }
        for (cell, bel) in homes {
            ctx.bind_bel(bel, cell, legalised_strength(ctx, cell));
        }
    }
    accepted
}

/// The BEL each cell of a chain move came from.
type Homes = FxHashMap<CellId, BelId>;

/// Unbinds `cell` and records its first BEL.
fn lift(ctx: &mut Context, cell: CellId, homes: &mut Homes) {
    if let Some(bel) = ctx.design.cell(cell).bel {
        homes.entry(cell).or_insert(bel);
        ctx.unbind_bel(bel);
    }
}

fn legalised_strength(ctx: &Context, cell: CellId) -> PlaceStrength {
    match ctx.design.cell(cell).cluster {
        Some(_) => PlaceStrength::Strong,
        None => PlaceStrength::Weak,
    }
}

/// Bind a cluster at `new_base`. An occupant takes the BEL that its new neighbour left,
/// and a clustered one brings its whole cluster. `None` leaves a partial move in `homes`.
fn move_chain(ctx: &mut Context, root: CellId, new_base: BelId, homes: &mut Homes) -> Option<()> {
    let mut queue: Vec<(CellId, BelId)> = vec![(root, new_base)];
    while let Some((cluster, base)) = queue.pop() {
        let dest = ctx.cluster_placement(cluster, base)?;
        for &(cell, _) in &dest {
            lift(ctx, cell, homes);
        }
        for (cell, target) in dest {
            if let Some(occupant) = ctx.conflicting_bel_cell(target) {
                let vacated = *homes.get(&cell)?;
                let info = ctx.design.cell(occupant);
                if !ctx.bel(vacated).is_available()
                    || homes.contains_key(&occupant)
                    || info.bel_strength > PlaceStrength::Strong
                {
                    return None;
                }
                if let Some(other) = info.cluster {
                    queue.push((other, displaced_root_bel(ctx, other, occupant, vacated)?));
                    let members = ctx.design.clusters.get(&other);
                    for member in members.map_or_default(|cluster| cluster.members.clone()) {
                        lift(ctx, member, homes);
                    }
                } else {
                    lift(ctx, occupant, homes);
                    ctx.bind_bel(vacated, occupant, PlaceStrength::Weak);
                }
            } else if !ctx.bel(target).is_available() {
                return None;
            }
            if !ctx.bind_bel(target, cell, legalised_strength(ctx, cell)) {
                return None;
            }
        }
    }
    Some(())
}

/// Where the root of `cluster` must go so that `member` lands on `member_bel`.
pub(in crate::placer) fn displaced_root_bel(
    ctx: &Context,
    cluster: CellId,
    member: CellId,
    member_bel: BelId,
) -> Option<BelId> {
    let loc = |bel| ctx.chipdb().bel_loc(bel);
    let from = loc(placed_bel(ctx, member));
    let root = loc(placed_bel(ctx, ctx.cluster_root_cell(cluster)));
    let to = loc(member_bel);
    ctx.bel_by_location(Loc {
        x: to.x + (root.x - from.x),
        y: to.y + (root.y - from.y),
        z: to.z + (root.z - from.z),
    })
}

/// Score `moved` at its current BELs and commit the cost when the move is accepted.
/// Upstream's constraint-distance term is zero here, because a chain keeps its shape.
fn accept_and_commit(
    ctx: &mut Context,
    cost: &mut CostModel,
    cfg: &RefineCfg,
    moved: &[CellId],
    temp: f64,
) -> bool {
    let staged = cost.stage(ctx, cfg, moved);
    let accepted = accept(ctx, weighted_delta(cost, &staged, cfg), temp);
    if accepted {
        cost.commit(staged);
    }
    accepted
}

/// Timing and wirelength deltas, each normalised by its current total so
/// neither unit dominates.
fn weighted_delta(cost: &CostModel, staged: &Staged, cfg: &RefineCfg) -> f64 {
    const EPSILON: f64 = 1e-20;
    cfg.lambda * (staged.timing_delta / cost.timing.max(EPSILON))
        + (1.0 - cfg.lambda) * (staged.wirelen_delta as f64 / (cost.wirelen as f64).max(EPSILON))
}

/// Metropolis acceptance; at refinement temperature almost, not exactly, greedy.
fn accept(ctx: &mut Context, delta: f64, temp: f64) -> bool {
    if delta < 0.0 {
        return true;
    }
    if temp <= GREEDY_TEMPERATURE {
        return false;
    }
    let r = f64::from(ctx.rng_mut().rng()) / f64::from(0x3fff_ffff);
    r <= (-delta / temp).exp()
}

/// The context's own per-type lists, tile-sorted, so they double as the location index.
fn candidate_lists<'a>(
    ctx: &Context,
    cells: impl Iterator<Item = &'a CellId>,
) -> FxHashMap<IdString, Arc<[BelId]>> {
    let types: FxHashSet<IdString> = cells.map(|&cell| ctx.design.cell(cell).cell_type).collect();
    types
        .into_iter()
        .map(|t| (t, ctx.bels_valid_for_cell_type(t)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::example_context;
    use rstest::rstest;

    #[rstest]
    #[case::before_collapse(1_000, 1_000, 99_990, 100_000, false)]
    #[case::collapsed_small_gain(100, 1_000, 99_990, 100_000, true)]
    #[case::collapsed_large_gain(100, 1_000, 99_000, 100_000, false)]
    #[case::collapsed_no_gain(100, 1_000, 100_000, 100_000, true)]
    #[case::at_collapse_ratio(200, 1_000, 99_990, 100_000, false)]
    fn tail_stop_needs_collapse_and_small_gain(
        #[case] n_accept: u64,
        #[case] peak_accept: u64,
        #[case] wirelen: i64,
        #[case] best: i64,
        #[case] stops: bool,
    ) {
        assert_eq!(
            stops_in_tail(n_accept, peak_accept, wirelen, best, 0.0005),
            stops
        );
    }

    /// `is_valid_for_cell_type` does not follow aliases, so an alias list is empty.
    #[test]
    fn candidate_lists_do_not_scale_with_cell_type_count() {
        let mut ctx = example_context();
        let lut = ctx.id("LUT6");
        let mut cells = vec![ctx.design.add_cell(ctx.id("lut"), lut)];
        for i in 0..50 {
            let alias = format!("ALIAS{i}");
            ctx.add_cell_type_alias(&alias, "LUT6");
            let ty = ctx.id(alias.as_str());
            cells.push(ctx.design.add_cell(ctx.id(format!("c{i}").as_str()), ty));
        }
        let lists = candidate_lists(&ctx, cells.iter());
        let lut_list = ctx.bucket_bel_list(lut);
        assert!(Arc::ptr_eq(&lists[&lut], &lut_list));
        for (&ty, list) in &lists {
            assert!(ty == lut || list.is_empty(), "{}", ctx.name_of(ty));
        }
    }
}
