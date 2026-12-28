//! Port of upstream `SAPlacer::place(refine = true)` (`common/place/placer1.cc`).
//! Unlike a cold anneal: small starting radius, near-zero temperature, and exit
//! after a single iteration without improvement.

use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;

use crate::chipdb::{BelId, Loc};
use crate::common::{IdString, PlaceStrength};
use crate::context::Context;
use crate::netlist::CellId;
use crate::netlist::NetId;
use crate::placer::PlacerError;
use crate::sta::{
    DelayBounds, InterconnectModel, InterconnectStage, NetSink, PlacedEstimate, StaSession,
    StaSessionError, NOTIONAL_CLASSLESS_PIPS,
};

use super::config::{RefineCfg, RefineDelays, RefineStats};
use super::cost::CostModel;
use super::exit_delay::{ArcDelays, ExitDelays};

const EXIT_TEMPERATURE: f64 = 1e-7;
const ACCEPT_COLLAPSE_RATIO: u64 = 5;
const GREEDY_TEMPERATURE: f64 = 1e-8;
const MAX_PICK_ATTEMPTS: usize = 64;

/// The placement must already be legal; cells bound above `STRONG` are pinned.
pub fn refine_placement(ctx: &mut Context, cfg: &RefineCfg) -> Result<RefineStats, PlacerError> {
    let mut autoplaced: Vec<CellId> = Vec::new();
    let mut chain_basis: Vec<CellId> = Vec::new();
    for (cell_id, cell) in ctx.design.iter_alive_cells() {
        if cell.bel.is_none() || cell.bel_strength > PlaceStrength::Strong {
            continue;
        }
        match cell.cluster {
            // Non-root cluster members move only with their root.
            Some(root) if root != cell_id => continue,
            Some(_) => chain_basis.push(cell_id),
            None => autoplaced.push(cell_id),
        }
    }

    let mut stats = RefineStats {
        autoplaced: autoplaced.len(),
        chain_basis: chain_basis.len(),
        ..RefineStats::default()
    };
    if autoplaced.is_empty() && chain_basis.is_empty() {
        return Ok(stats);
    }

    ctx.ensure_bel_buckets();
    let bels_by_type = candidate_lists(ctx, &autoplaced, &chain_basis);
    let (max_x, max_y) = fabric_extent(ctx);

    let exits = crate::env::flag("EISENJOCH_LU_EXIT")
        .then(|| ExitDelays::build(ctx))
        .transpose()?;
    let arc_delays = ArcDelays { exits };
    let nets: Vec<NetId> = ctx.design.iter_alive_nets().map(|(net, _)| net).collect();
    let mut sta = match cfg.timing_driven {
        true => {
            let model =
                InterconnectModel::new(ctx, NOTIONAL_CLASSLESS_PIPS, PlacedEstimate::ExactSearch)
                    .map_err(StaSessionError::from)?;
            Some(match cfg.delays {
                RefineDelays::ExactSearch => {
                    StaSession::build(ctx, model, InterconnectStage::Placed)?
                }
                RefineDelays::Predicted => {
                    let mut sta = StaSession::build_ideal(ctx, model)?;
                    let delays = predicted_delays(ctx, &arc_delays, &sta, &nets)?;
                    sta.set_connection_delays(&delays)?;
                    sta
                }
            })
        }
        false => None,
    };

    let mut cost = CostModel::build(ctx, &arc_delays);
    cost.refresh(ctx, sta.as_ref(), cfg);
    stats.wirelen_before = cost.wirelen;
    stats.timing.cost_before = cost.timing;
    stats.timing.critical_arcs = cost.critical_arcs();

    let mut temp = cfg.temp;
    let mut diameter = cfg.diameter;
    let mut avg_wirelen = cost.wirelen;
    let mut min_wirelen = cost.wirelen;
    let mut n_no_progress = 0usize;
    let mut peak_accept = 0u64;
    let combined_stop = crate::env::flag("EISENJOCH_LU_STOP");

    for iter in 1.. {
        let mut n_move = 0u64;
        let mut n_accept = 0u64;
        let mut improved = false;
        let before = (cost.timing, cost.wirelen);

        for _ in 0..cfg.inner_iters {
            for &cell in &autoplaced {
                let Some(target) =
                    random_bel_for_cell(ctx, &bels_by_type, cell, diameter, cfg, None)
                else {
                    continue;
                };
                if Some(target) == ctx.design.cell(cell).bel {
                    continue;
                }
                n_move += 1;
                if try_swap_position(ctx, &mut cost, cfg, cell, target, temp) {
                    n_accept += 1;
                }
            }
            for &root in &chain_basis {
                let root_bel = ctx.design.cell(root).bel.expect("chain root is placed");
                let base_z = ctx.chipdb().bel_loc(root_bel).z;
                let Some(target) =
                    random_bel_for_cell(ctx, &bels_by_type, root, diameter, cfg, Some(base_z))
                else {
                    continue;
                };
                if target == root_bel {
                    continue;
                }
                n_move += 1;
                if try_swap_chain(ctx, &mut cost, cfg, root, target, temp) {
                    n_accept += 1;
                }
            }
        }

        stats.moves_tried += n_move;
        stats.moves_accepted += n_accept;
        stats.iterations = iter;
        ctx.offer_live(crate::live::LiveProgress::bound("refine", Some(iter)))?;

        peak_accept = peak_accept.max(n_accept);
        let iteration_gain = -blended_change(
            cfg.lambda,
            (cost.timing - before.0, before.0),
            ((cost.wirelen - before.1) as f64, before.1 as f64),
        );
        let tail_stop = !combined_stop
            && cfg.tail_gain.is_some_and(|gain| {
                stops_in_tail(n_accept, peak_accept, cost.wirelen, min_wirelen, gain)
            });
        if combined_stop {
            improved = iteration_gain > 0.0;
        } else if cost.wirelen < min_wirelen {
            min_wirelen = cost.wirelen;
            improved = true;
        }
        if improved {
            n_no_progress = 0;
        } else {
            n_no_progress += 1;
        }

        if (temp <= EXIT_TEMPERATURE && n_no_progress >= 1) || tail_stop {
            break;
        }

        let r_accept = if n_move == 0 {
            0.0
        } else {
            n_accept as f64 / n_move as f64
        };
        let m = max_x.max(max_y) + 1;
        if cost.wirelen < (95 * avg_wirelen) / 100 && cost.wirelen > 0 {
            avg_wirelen = (8 * avg_wirelen + 2 * cost.wirelen) / 10;
        } else {
            let diam_next = diameter as f64 * (1.0 - 0.44 + r_accept);
            diameter = ((diam_next + 0.5) as i32).clamp(1, m);
            if r_accept > 0.96 {
                temp *= 0.5;
            } else if r_accept > 0.8 {
                temp *= 0.9;
            } else if r_accept > 0.15 && diameter > 1 {
                temp *= 0.95;
            } else {
                temp *= 0.8;
            }
        }

        if let Some(sta) = &mut sta {
            match cfg.delays {
                RefineDelays::ExactSearch => {
                    sta.update_nets(ctx, InterconnectStage::Placed, &nets)?;
                }
                RefineDelays::Predicted => {
                    let delays = predicted_delays(ctx, &arc_delays, sta, &nets)?;
                    sta.set_connection_delays(&delays)?;
                }
            }
        }
        // Criticalities have moved, and a full rebuild stops rounding drift.
        cost.refresh(ctx, sta.as_ref(), cfg);
        if combined_stop && n_accept * ACCEPT_COLLAPSE_RATIO < peak_accept {
            let retimed_gain = -blended_change(
                cfg.lambda,
                (cost.timing - before.0, before.0),
                ((cost.wirelen - before.1) as f64, before.1 as f64),
            );
            if cfg.tail_gain.is_some_and(|gain| retimed_gain < gain) {
                break;
            }
        }
    }

    stats.wirelen_after = cost.wirelen;
    stats.timing.cost_after = cost.timing;
    if crate::env::flag("EISENJOCH_LU_LUT6") {
        eprintln!(
            "[refine] {stats:?} {:?}",
            crate::placer::lone_luts::move_lone_luts(ctx)
        );
    }
    Ok(stats)
}

/// True once the accept rate has collapsed, leaving greedy diameter-1 moves, and the
/// iteration ended less than `gain` of `best` below it.
fn stops_in_tail(n_accept: u64, peak_accept: u64, wirelen: i64, best: i64, gain: f64) -> bool {
    n_accept * ACCEPT_COLLAPSE_RATIO < peak_accept && wirelen as f64 > best as f64 * (1.0 - gain)
}

/// Every timed connection at [`ArcDelays::predict`], the estimate the move cost uses, as
/// upstream `placer1` times with `predictArcDelay`.
fn predicted_delays(
    ctx: &Context,
    arc_delays: &ArcDelays,
    sta: &StaSession,
    nets: &[NetId],
) -> Result<Vec<(NetSink, DelayBounds)>, StaSessionError> {
    let mut delays = Vec::new();
    for &net in nets {
        let users = ctx.design.net(net).users();
        for user in sta.timed_users(net)? {
            let delay = arc_delays.predict(ctx, net, users[user as usize]);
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
    let cell_type = ctx.design.cell(cell).cell_type;
    let bels = bels_by_type.get(&cell_type)?;
    let curr = ctx.chipdb().bel_loc(ctx.design.cell(cell).bel?);
    let region = ctx.design.cell(cell).region;
    let whole_fabric =
        cfg.min_bels_for_grid_pick >= 0 && (bels.len() as i32) < cfg.min_bels_for_grid_pick;

    // Upstream spins forever; bounded so an empty window cannot hang the placer.
    for _ in 0..MAX_PICK_ATTEMPTS {
        let bucket = match whole_fabric {
            true => &bels[..],
            false => {
                let nx = ctx.rng_mut().rng_n(2 * diameter + 1) + (curr.x - diameter).max(0);
                let ny = ctx.rng_mut().rng_n(2 * diameter + 1) + (curr.y - diameter).max(0);
                ctx.bucket_grid(bels).at(nx, ny)
            }
        };
        if bucket.is_empty() {
            continue;
        }
        let bel = bucket[ctx.rng_mut().rng_n(bucket.len() as i32) as usize];
        if let Some(z) = force_z {
            if ctx.chipdb().bel_loc(bel).z != z {
                continue;
            }
        }
        if let Some(rid) = region {
            if !ctx.is_bel_in_region(bel, rid) {
                continue;
            }
        }
        return Some(bel);
    }
    None
}

/// Move one unclustered cell, swapping with whatever occupies the target.
fn try_swap_position(
    ctx: &mut Context,
    cost: &mut CostModel<'_>,
    cfg: &RefineCfg,
    cell: CellId,
    new_bel: BelId,
    temp: f64,
) -> bool {
    if ctx.design.cell(cell).cluster.is_some() {
        return false;
    }
    let old_bel = ctx.design.cell(cell).bel.expect("movable cell is placed");
    let other = ctx.conflicting_bel_cell(new_bel);
    if let Some(oc) = other {
        let info = ctx.design.cell(oc);
        // A swap partner must itself be free to move, and free to move alone.
        if info.cluster.is_some() || info.bel_strength > PlaceStrength::Weak {
            return false;
        }
    }

    let cell_type = ctx.design.cell(cell).cell_type;
    if !ctx.bel(new_bel).is_valid_for_cell_type(cell_type) {
        return false;
    }
    if let Some(oc) = other {
        let other_type = ctx.design.cell(oc).cell_type;
        if !ctx.bel(old_bel).is_valid_for_cell_type(other_type) {
            return false;
        }
    }

    ctx.unbind_bel(old_bel);
    if other.is_some() {
        ctx.unbind_bel(new_bel);
    }
    ctx.bind_bel(new_bel, cell, PlaceStrength::Weak);
    if let Some(oc) = other {
        ctx.bind_bel(old_bel, oc, PlaceStrength::Weak);
    }

    let restore = |ctx: &mut Context| {
        ctx.unbind_bel(new_bel);
        if other.is_some() {
            ctx.unbind_bel(old_bel);
        }
        ctx.bind_bel(old_bel, cell, PlaceStrength::Weak);
        if let Some(oc) = other {
            ctx.bind_bel(new_bel, oc, PlaceStrength::Weak);
        }
    };

    // Both ends: vacating a BEL can invalidate the tile it left.
    if !ctx.is_bel_location_valid(new_bel) || !ctx.is_bel_location_valid(old_bel) {
        restore(ctx);
        return false;
    }

    let mut moved = vec![cell];
    moved.extend(other);
    let staged = cost.stage(ctx, cfg, &moved);
    // Upstream's constraint-distance term is zero here: both cells are unclustered.
    let delta = weighted_delta(cost, &staged, cfg);
    if accept(ctx, delta, temp) {
        cost.commit(staged);
        true
    } else {
        restore(ctx);
        false
    }
}

/// Move a whole cluster to a new base, displacing occupants, recursively for
/// clustered ones.
fn try_swap_chain(
    ctx: &mut Context,
    cost: &mut CostModel<'_>,
    cfg: &RefineCfg,
    root: CellId,
    new_base: BelId,
    temp: f64,
) -> bool {
    let mut moved: FxHashMap<CellId, BelId> = FxHashMap::default();
    let mut queue: Vec<(CellId, BelId)> = vec![(root, new_base)];
    let mut ok = true;

    'outer: while let Some((cluster, base)) = queue.pop() {
        let Some(dest) = ctx.cluster_placement(cluster, base) else {
            ok = false;
            break;
        };
        // Rip the cluster up first so its own bels count as free below.
        for &(cid, _) in &dest {
            if let Some(bel) = ctx.design.cell(cid).bel {
                moved.entry(cid).or_insert(bel);
                ctx.unbind_bel(bel);
            }
        }
        for &(cid, target) in &dest {
            let old_bel = moved.get(&cid).copied();
            let bound = ctx.conflicting_bel_cell(target);
            if let Some(b) = bound {
                let Some(old_bel) = old_bel else {
                    ok = false;
                    break 'outer;
                };
                if !ctx.bel(old_bel).is_available() {
                    ok = false;
                    break 'outer;
                }
                if moved.contains_key(&b) || ctx.design.cell(b).bel_strength > PlaceStrength::Strong
                {
                    ok = false;
                    break 'outer;
                }
                match ctx.design.cell(b).cluster {
                    Some(other_root) => {
                        let b_bel = ctx.design.cell(b).bel.expect("bound cell is placed");
                        let root_bel = ctx
                            .design
                            .cell(ctx.cluster_root_cell(other_root))
                            .bel
                            .expect("cluster root is placed");
                        let old_loc = ctx.chipdb().bel_loc(old_bel);
                        let b_loc = ctx.chipdb().bel_loc(b_bel);
                        let r_loc = ctx.chipdb().bel_loc(root_bel);
                        let new_loc = Loc {
                            x: old_loc.x + (r_loc.x - b_loc.x),
                            y: old_loc.y + (r_loc.y - b_loc.y),
                            z: old_loc.z + (r_loc.z - b_loc.z),
                        };
                        let Some(new_root_bel) = ctx.bel_by_location(new_loc) else {
                            ok = false;
                            break 'outer;
                        };
                        let members: Vec<CellId> = ctx
                            .design
                            .clusters
                            .get(&other_root)
                            .map(|c| c.members.clone())
                            .unwrap_or_default();
                        for m in members {
                            if let Some(mb) = ctx.design.cell(m).bel {
                                moved.entry(m).or_insert(mb);
                                ctx.unbind_bel(mb);
                            }
                        }
                        queue.push((other_root, new_root_bel));
                    }
                    None => {
                        moved.entry(b).or_insert(b_bel_of(ctx, b));
                        if let Some(bb) = ctx.design.cell(b).bel {
                            ctx.unbind_bel(bb);
                        }
                        ctx.bind_bel(old_bel, b, PlaceStrength::Weak);
                    }
                }
            } else if !ctx.bel(target).is_available() {
                ok = false;
                break 'outer;
            }
            let strength = match ctx.design.cell(cid).cluster {
                Some(_) => PlaceStrength::Strong,
                None => PlaceStrength::Weak,
            };
            if !ctx.bind_bel(target, cid, strength) {
                ok = false;
                break 'outer;
            }
        }
    }

    let rollback = |ctx: &mut Context, moved: &FxHashMap<CellId, BelId>| {
        for &cid in moved.keys() {
            if let Some(bel) = ctx.design.cell(cid).bel {
                ctx.unbind_bel(bel);
            }
        }
        for (&cid, &bel) in moved.iter() {
            let strength = match ctx.design.cell(cid).cluster {
                Some(_) => PlaceStrength::Strong,
                None => PlaceStrength::Weak,
            };
            ctx.bind_bel(bel, cid, strength);
        }
    };

    if !ok {
        rollback(ctx, &moved);
        return false;
    }

    let disturbed: Vec<CellId> = moved.keys().copied().collect();
    for &cid in &disturbed {
        let Some(bel) = ctx.design.cell(cid).bel else {
            rollback(ctx, &moved);
            return false;
        };
        if !ctx.is_bel_location_valid(bel) {
            rollback(ctx, &moved);
            return false;
        }
        if let Some(rid) = ctx.design.cell(cid).region {
            if !ctx.is_bel_in_region(bel, rid) {
                rollback(ctx, &moved);
                return false;
            }
        }
    }

    let staged = cost.stage(ctx, cfg, &disturbed);
    let delta = weighted_delta(cost, &staged, cfg);
    if accept(ctx, delta, temp) {
        cost.commit(staged);
        true
    } else {
        rollback(ctx, &moved);
        false
    }
}

fn b_bel_of(ctx: &Context, cell: CellId) -> BelId {
    ctx.design.cell(cell).bel.expect("bound cell is placed")
}

/// Timing and wirelength deltas, each normalised by its current total so
/// neither unit dominates.
fn weighted_delta(cost: &CostModel<'_>, staged: &super::cost::Staged, cfg: &RefineCfg) -> f64 {
    blended_change(
        cfg.lambda,
        (staged.timing_delta, cost.timing),
        (staged.wirelen_delta as f64, cost.wirelen as f64),
    )
}

/// Each pair is a change and the total that it is relative to.
fn blended_change(lambda: f64, timing: (f64, f64), wirelen: (f64, f64)) -> f64 {
    const EPSILON: f64 = 1e-20;
    lambda * (timing.0 / timing.1.max(EPSILON))
        + (1.0 - lambda) * (wirelen.0 / wirelen.1.max(EPSILON))
}

/// Metropolis acceptance; at refinement temperature almost, not exactly, greedy.
fn accept(ctx: &mut Context, delta: f64, temp: f64) -> bool {
    if delta < 0.0 {
        return true;
    }
    if temp <= GREEDY_TEMPERATURE {
        return false;
    }
    let r = ctx.rng_mut().rng() as f64 / 0x3fff_ffff as f64;
    r <= (-delta / temp).exp()
}

fn fabric_extent(ctx: &Context) -> (i32, i32) {
    (
        (ctx.chipdb().width() - 1).max(1),
        (ctx.chipdb().height() - 1).max(1),
    )
}

/// The context's own per-type lists, tile-sorted, so they double as the location index.
fn candidate_lists(
    ctx: &Context,
    autoplaced: &[CellId],
    chain_basis: &[CellId],
) -> FxHashMap<IdString, Arc<[BelId]>> {
    let types: FxHashSet<IdString> = autoplaced
        .iter()
        .chain(chain_basis)
        .map(|&c| ctx.design.cell(c).cell_type)
        .collect();
    types
        .into_iter()
        .map(|t| (t, ctx.bels_valid_for_cell_type(t)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chipdb::ChipDb;
    use crate::context::example_context;
    use crate::netlist::PortType;
    use crate::packer::helpers::connect_port;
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

    const LUTS: usize = 240;
    const PACKED_FFS: usize = 40;

    fn xc7a200t() -> Context {
        let repo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let constids = repo.join("third_party/nextpnr/himbaechel/uarch/xilinx/constids.inc");
        let known = crate::chipdb::parse_constids_inc(
            &std::fs::read_to_string(constids).expect("read constids"),
        );
        let path = repo.join("chip_database/chipdb-xc7a200t.bin");
        Context::new(ChipDb::load_with_known_constids(&path, &known).expect("load the chipdb"))
    }

    fn add_cell(ctx: &mut Context, name: &str, kind: &str, input: &str, output: &str) -> CellId {
        let cell = ctx.design.add_cell(ctx.id(name), ctx.id(kind));
        let (input, output) = (ctx.id(input), ctx.id(output));
        ctx.design.cell_edit(cell).add_port(input, PortType::In);
        ctx.design.cell_edit(cell).add_port(output, PortType::Out);
        let net = ctx.design.add_net(ctx.id(format!("{name}_out").as_str()));
        connect_port(ctx, cell, output, net);
        cell
    }

    fn drive(ctx: &mut Context, driver: &str, sink: CellId, input: &str) {
        let net = ctx.id(format!("{driver}_out").as_str());
        let net = ctx.design.net_by_name(net).expect("driver net");
        let input = ctx.id(input);
        connect_port(ctx, sink, input, net);
    }

    fn lut(ctx: &mut Context, name: &str) -> CellId {
        add_cell(ctx, name, "SLICE_LUTX", "A1", "O6")
    }

    fn clb_tiles(ctx: &Context) -> Vec<i32> {
        (0..ctx.chipdb().num_tiles())
            .filter(|&tile| ctx.chipdb().tile_type_name(tile).starts_with("CLBL"))
            .collect()
    }

    fn bind(ctx: &mut Context, cell: CellId, tile: i32, z: i32) {
        let (x, y) = ctx.chipdb().tile_xy(tile);
        let bel = ctx.bel_by_location(Loc::new(x, y, z)).expect("slice BEL");
        assert!(ctx.bind_bel(bel, cell, PlaceStrength::Weak), "bind z {z}");
    }

    fn arc_delays(ctx: &Context) -> ArcDelays {
        ArcDelays {
            exits: Some(ExitDelays::build(ctx).expect("real site delays")),
        }
    }

    #[rstest]
    #[case::critical_on_the_five_lut(1.0, 0.1, true)]
    #[case::critical_on_the_six_lut(0.1, 1.0, false)]
    #[ignore = "needs chip_database/chipdb-xc7a200t.bin built with real site delays"]
    fn a_pair_swaps_when_it_gives_the_critical_lut_the_six_lut(
        #[case] five_weight: f64,
        #[case] six_weight: f64,
        #[case] swaps: bool,
    ) {
        let mut ctx = xc7a200t();
        let [five, six, far] = ["five", "six", "far"].map(|name| lut(&mut ctx, name));
        for (driver, sink) in [("far", five), ("far", six), ("five", far)] {
            drive(&mut ctx, driver, sink, "A1");
        }
        let a2 = ctx.id("A2");
        ctx.design.cell_edit(far).add_port(a2, PortType::In);
        drive(&mut ctx, "six", far, "A2");
        crate::packer::pack(&mut ctx, None).expect("pack");
        let tiles = clb_tiles(&ctx);
        for (cell, tile, z) in [(six, tiles[0], 0), (five, tiles[0], 1), (far, tiles[9], 0)] {
            bind(&mut ctx, cell, tile, z);
        }
        let bel_of = |ctx: &Context, cell| ctx.design.cell(cell).bel.expect("placed");
        let (five_bel, six_bel) = (bel_of(&ctx, five), bel_of(&ctx, six));

        ctx.ensure_bel_buckets();
        let cfg = RefineCfg::default();
        let lists = candidate_lists(&ctx, &[five], &[]);
        let proposed = (0..10_000)
            .any(|_| random_bel_for_cell(&mut ctx, &lists, five, 1, &cfg, None) == Some(six_bel));
        assert!(proposed, "the other half of the eighth is never proposed");

        let delays = arc_delays(&ctx);
        let mut cost = CostModel::build(&ctx, &delays);
        cost.refresh(&ctx, None, &cfg);
        let five_net = ctx.design.net_by_name(ctx.id("five_out")).expect("net");
        let six_net = ctx.design.net_by_name(ctx.id("six_out")).expect("net");
        cost.weigh_arcs(&ctx, |net, _| match net {
            net if net == five_net => five_weight,
            net if net == six_net => six_weight,
            _ => 0.0,
        });
        let accepted = try_swap_position(&mut ctx, &mut cost, &cfg, five, six_bel, cfg.temp);
        assert_eq!(accepted, swaps);
        let expected = match swaps {
            true => (six_bel, five_bel),
            false => (five_bel, six_bel),
        };
        assert_eq!((bel_of(&ctx, five), bel_of(&ctx, six)), expected);
    }

    #[rstest]
    #[case::greedy(1e-7)]
    #[case::hot(1.0)]
    #[ignore = "needs chip_database/chipdb-xc7a200t.bin built with real site delays"]
    fn incremental_cost_equals_a_rebuild_after_many_moves(#[case] temp: f64) {
        let mut ctx = xc7a200t();
        let names: Vec<String> = (0..LUTS).map(|i| format!("lut{i}")).collect();
        let luts: Vec<CellId> = names.iter().map(|name| lut(&mut ctx, name)).collect();
        for (i, &cell) in luts.iter().enumerate() {
            drive(&mut ctx, &names[(i / 3 + 7 * (i % 3)) % LUTS], cell, "A1");
        }
        for (i, name) in names.iter().enumerate().take(PACKED_FFS) {
            let ff = add_cell(&mut ctx, &format!("ff{i}"), "SLICE_FFX", "D", "Q");
            drive(&mut ctx, name, ff, "D");
        }
        crate::packer::pack(&mut ctx, None).expect("pack");
        let tiles = clb_tiles(&ctx);
        let (mut free, mut roots) = (Vec::new(), Vec::new());
        for (i, &cell) in luts.iter().enumerate() {
            let (tile, z) = (tiles[i / 12], (i % 8) as i32 * 16 + i32::from(i % 12 >= 8));
            match ctx.design.cell(cell).cluster {
                None => {
                    bind(&mut ctx, cell, tile, z);
                    free.push(cell);
                }
                Some(root) => {
                    let (x, y) = ctx.chipdb().tile_xy(tile);
                    let bel = ctx.bel_by_location(Loc::new(x, y, z)).expect("slice BEL");
                    for (member, bel) in ctx.cluster_placement(root, bel).expect("LUT and FF fit") {
                        assert!(ctx.bind_bel(bel, member, PlaceStrength::Strong));
                    }
                    roots.push(root);
                }
            }
        }

        ctx.ensure_bel_buckets();
        let cfg = RefineCfg::default();
        let lists = candidate_lists(&ctx, &free, &roots);
        let delays = arc_delays(&ctx);
        let weight = |net: NetId, user: usize| f64::from((net.raw() * 31 + user as u32) % 17);
        let mut cost = CostModel::build(&ctx, &delays);
        cost.refresh(&ctx, None, &cfg);
        cost.weigh_arcs(&ctx, weight);
        let mut inside_a_tile = 0;
        for _ in 0..40 {
            for &cell in &free {
                let from = ctx.design.cell(cell).bel.expect("placed");
                if let Some(to) = random_bel_for_cell(&mut ctx, &lists, cell, 2, &cfg, None) {
                    let moved =
                        to != from && try_swap_position(&mut ctx, &mut cost, &cfg, cell, to, temp);
                    inside_a_tile += usize::from(moved && to.tile() == from.tile());
                }
            }
            for &root in &roots {
                let from = ctx.design.cell(root).bel.expect("placed");
                let z = ctx.chipdb().bel_loc(from).z;
                if let Some(to) = random_bel_for_cell(&mut ctx, &lists, root, 2, &cfg, Some(z)) {
                    if to != from {
                        try_swap_chain(&mut ctx, &mut cost, &cfg, root, to, temp);
                    }
                }
            }
        }
        assert!(inside_a_tile > 0, "no accepted move stayed in its tile");

        let mut rebuilt = CostModel::build(&ctx, &delays);
        rebuilt.refresh(&ctx, None, &cfg);
        rebuilt.weigh_arcs(&ctx, weight);
        assert_eq!(cost.wirelen, rebuilt.wirelen);
        assert!(
            (cost.timing - rebuilt.timing).abs() <= 1e-9 * rebuilt.timing,
            "incremental {} against rebuilt {}",
            cost.timing,
            rebuilt.timing
        );
    }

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
        let lists = candidate_lists(&ctx, &cells, &[]);
        let lut_list = ctx.bucket_bel_list(lut);
        assert!(Arc::ptr_eq(&lists[&lut], &lut_list));
        // `is_valid_for_cell_type` does not follow aliases, so neither do these.
        for (&ty, list) in &lists {
            assert!(ty == lut || list.is_empty(), "{}", ctx.name_of(ty));
        }
    }
}
