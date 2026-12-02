//! Scoring a cell at a candidate position, full scans for the best one, and
//! the per-design summaries and bounding boxes the sweeps read.

use super::dist_cache::{DistCache, NetInfo};
use super::net_info::{coord_to_node, position_to_node, CellNetMap};
use crate::common::IdString;
use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::opt_trans::config::OptTransPlacerCfg;
use crate::placer::opt_trans::diag::{self, BoundingBoxes, FixedCellRow, PlateauStat};
use crate::placer::opt_trans::legality::CellValidityMask;
use crate::placer::opt_trans::network::PipeNetwork;
use crate::placer::type_aware::TypeAwarePlacement;

#[derive(Clone, Copy)]
pub(super) struct NetCostModel<'a> {
    pub(super) net_infos: &'a [NetInfo],
    pub(super) dist_cache: &'a DistCache,
    pub(super) network: &'a PipeNetwork,
    pub(super) cfg: &'a OptTransPlacerCfg,
}

pub(super) fn evaluate_cell_at(
    cell_idx: usize,
    gx: i32,
    gy: i32,
    cell_nets: &[(usize, usize)],
    model: &NetCostModel<'_>,
    validity: &CellValidityMask,
) -> f64 {
    let NetCostModel {
        net_infos,
        dist_cache,
        network,
        cfg,
    } = *model;
    // Refuse tiles that can't host this cell type. This propagates
    // through every caller (BB, fullscan, bisection) via their
    // existing "pick min finite cost" logic — no per-caller edit needed.
    if !validity.is_valid(cell_idx, gx, gy) {
        return f64::INFINITY;
    }
    if cell_nets.is_empty() {
        return 0.0;
    }

    let node = coord_to_node(network, gx, gy);
    let steiner_w = cfg.steiner_weight;
    let mst_w = cfg.mst_edge_weight;
    let width = network.width as usize;
    // Candidate position in network grid coords. `gx`/`gy` are already in
    // that system (see `coord_to_node` call above), so no conversion.
    let cand_nx = gx as f64;
    let cand_ny = gy as f64;
    let mut cost = 0.0;
    for &(net_idx, pin_idx) in cell_nets {
        let info = &net_infos[net_idx];
        let pin = &info.pins[pin_idx];
        debug_assert_eq!(pin.cell_idx, Some(cell_idx));

        let weight = dist_cache.path_weight[net_idx];

        if dist_cache.hub_labels || !pin.is_driver {
            // The candidate is a root tile. A constrained child can use a
            // different part of the routing field even when its root stays put.
            let offset = if dist_cache.hub_labels {
                info.pin_src[pin_idx].cluster_offset()
            } else {
                None
            };
            let d = if let Some((dx, dy)) = offset {
                let terminal = position_to_node(
                    network,
                    network.net_to_tile(cand_nx) + dx,
                    network.net_to_tile(cand_ny) + dy,
                );
                dist_cache.get(net_idx, terminal)
            } else {
                dist_cache.get_at(net_idx, node, gx, gy)
            };
            if !d.is_finite() {
                return f64::INFINITY;
            }
            cost += weight * d;
        }

        // 1-Steiner pseudo-node term: pull every pin (driver + sinks) toward
        // the shared per-net centroid. This is the pairwise sink-sink
        // coupling that the driver-anchored star model is missing.
        if steiner_w > 0.0 {
            let cx = dist_cache.steiner_cx[net_idx];
            let cy = dist_cache.steiner_cy[net_idx];
            let dx = (cand_nx - cx).abs();
            let dy = (cand_ny - cy).abs();
            cost += steiner_w * weight * (dx + dy);
        }

        // MST edge pull: net-level cost is `Σ |p_i - p_j|` over MST edges;
        // per-pin contribution is the sum of distances from candidate
        // position to each MST neighbour. No central attractor → no
        // crowding pathology of the centroid term.
        if mst_w > 0.0 && net_idx < dist_cache.mst_neighbors.len() {
            let nbrs = &dist_cache.mst_neighbors[net_idx];
            if pin_idx < nbrs.len() {
                for &nbr_pin in &nbrs[pin_idx] {
                    let nbr_node = info.pins[nbr_pin as usize].node;
                    let nbr_x = (nbr_node % width) as f64;
                    let nbr_y = (nbr_node / width) as f64;
                    let dx = (cand_nx - nbr_x).abs();
                    let dy = (cand_ny - nbr_y).abs();
                    cost += mst_w * weight * (dx + dy);
                }
            }
        }
    }

    // Lagrangian capacity term: pile on a per-tile pressure that grew
    // each iter from the count of rejected commits at this node. This is
    // a cell-density signal (not routing demand), so it bites tiles that
    // are full even when no net actually passes through them — the failure
    // mode that pure BPR misses.
    let tp_w = cfg.tile_pressure_weight;
    if tp_w > 0.0 && node < dist_cache.tile_pressure.len() {
        cost += tp_w * dist_cache.tile_pressure[node];
    }

    // Proximal term: `mu * |x - x_k|`, the displacement from where this cell
    // already sits. Two things at once.
    //
    // As optimisation, it turns each sweep into a proximal-point step —
    // minimise `f(x) + mu*|x - x_k|` rather than `f(x)` — which is the
    // standard way to make an iteration a descent on a surface you only
    // trust locally. The frozen dist_cache is exactly such a surface: it was
    // computed for the *previous* configuration.
    //
    // As mechanics, it damps the Jacobi swap. Every cell picks its argmin
    // against the same frozen field and all moves commit at once, so two
    // cells can trade places and re-create the configuration they left —
    // the move-level twin of the usage-level limit cycle. Charging for
    // distance travelled makes a swap cost something.
    //
    // Zero at the current tile by construction, so mu only ever breaks ties
    // in favour of staying put.
    let prox_w = cfg.proximal_weight;
    if prox_w > 0.0 {
        let cur_node = current_cell_node(cell_idx, cell_nets, net_infos);
        let cur_x = (cur_node % width) as f64;
        let cur_y = (cur_node / width) as f64;
        cost += prox_w * ((cand_nx - cur_x).abs() + (cand_ny - cur_y).abs());
    }

    cost
}

fn current_cell_node(
    cell_idx: usize,
    cell_nets: &[(usize, usize)],
    net_infos: &[NetInfo],
) -> usize {
    for &(net_idx, pin_idx) in cell_nets {
        let pin = &net_infos[net_idx].pins[pin_idx];
        if pin.cell_idx == Some(cell_idx) {
            return pin.node;
        }
    }
    0
}

pub(super) fn fullscan_find_best_position(
    cell_idx: usize,
    cell_nets: &[(usize, usize)],
    net_infos: &[NetInfo],
    dist_cache: &DistCache,
    network: &PipeNetwork,
    cfg: &OptTransPlacerCfg,
    validity: &CellValidityMask,
) -> (i32, i32) {
    let (pos, _) = fullscan_find_best_position_with_stats(
        cell_idx,
        cell_nets,
        &NetCostModel {
            net_infos,
            dist_cache,
            network,
            cfg,
        },
        validity,
        false,
    );
    pos
}

fn fullscan_find_best_position_with_stats(
    cell_idx: usize,
    cell_nets: &[(usize, usize)],
    model: &NetCostModel<'_>,
    validity: &CellValidityMask,
    collect_stats: bool,
) -> ((i32, i32), Option<PlateauStat>) {
    let NetCostModel {
        net_infos, network, ..
    } = *model;
    let cur_node = current_cell_node(cell_idx, cell_nets, net_infos);
    let mut best_x = network.nodes[cur_node].tile_x;
    let mut best_y = network.nodes[cur_node].tile_y;
    let mut best_cost = evaluate_cell_at(cell_idx, best_x, best_y, cell_nets, model, validity);

    // Buffer of all scanned finite costs (only when collecting stats).
    let mut cost_buf: Vec<f64> = if collect_stats {
        Vec::with_capacity((network.width as usize) * (network.height as usize))
    } else {
        Vec::new()
    };
    let mut stat = PlateauStat {
        cost_min: f64::INFINITY,
        cost_max: f64::NEG_INFINITY,
        ..PlateauStat::default()
    };

    for gy in 0..network.height {
        for gx in 0..network.width {
            let cost = evaluate_cell_at(cell_idx, gx, gy, cell_nets, model, validity);
            if collect_stats {
                diag::update_plateau(&mut stat, cost);
                if cost.is_finite() {
                    cost_buf.push(cost);
                }
            }
            if cost < best_cost {
                best_cost = cost;
                best_x = gx;
                best_y = gy;
            }
        }
    }

    let stats = if collect_stats {
        if best_cost.is_finite() {
            diag::classify_plateau(&mut stat, &cost_buf, best_cost);
        }
        Some(stat)
    } else {
        None
    };

    ((best_x, best_y), stats)
}

pub(super) fn compute_bounding_boxes(
    cell_x: &[f64],
    cell_y: &[f64],
    net_infos: &[NetInfo],
    network: &PipeNetwork,
) -> BoundingBoxes {
    // Movable BB — from cell_x / cell_y.
    let n = cell_x.len();
    let mut mnx = f64::INFINITY;
    let mut mxx = f64::NEG_INFINITY;
    let mut mny = f64::INFINITY;
    let mut mxy = f64::NEG_INFINITY;
    for i in 0..n {
        if cell_x[i] < mnx {
            mnx = cell_x[i];
        }
        if cell_x[i] > mxx {
            mxx = cell_x[i];
        }
        if cell_y[i] < mny {
            mny = cell_y[i];
        }
        if cell_y[i] > mxy {
            mxy = cell_y[i];
        }
    }
    let movable_w = (mxx - mnx).max(0.0).round() as i32;
    let movable_h = (mxy - mny).max(0.0).round() as i32;
    let area = (movable_w as f64) * (movable_h as f64);
    let fill = if area > 0.0 { n as f64 / area } else { 0.0 };

    // All-pin BB — includes fixed pins too (sampled via net_infos pin nodes).
    let mut amnx = i32::MAX;
    let mut amxx = i32::MIN;
    let mut amny = i32::MAX;
    let mut amxy = i32::MIN;
    for info in net_infos {
        for pin in &info.pins {
            let node = &network.nodes[pin.node];
            if node.tile_x < amnx {
                amnx = node.tile_x;
            }
            if node.tile_x > amxx {
                amxx = node.tile_x;
            }
            if node.tile_y < amny {
                amny = node.tile_y;
            }
            if node.tile_y > amxy {
                amxy = node.tile_y;
            }
        }
    }
    let all_w = (amxx - amnx).max(0);
    let all_h = (amxy - amny).max(0);

    BoundingBoxes {
        movable_w,
        movable_h,
        movable_fill: fill,
        all_w,
        all_h,
    }
}

/// Compute design-level summary for synthesis/mapping sanity check.
/// Returns (summary_lines, fixed_cell_rows).
pub(super) fn collect_design_summary(
    ctx: &Context,
    network: &PipeNetwork,
    idx_to_cell: &[CellId],
    cell_buckets: &[IdString],
    type_aware: &TypeAwarePlacement,
) -> (Vec<String>, Vec<FixedCellRow>) {
    use std::collections::BTreeMap;

    let mut summary = Vec::new();
    summary.push("=== Design summary ===".to_string());
    summary.push(format!(
        "chipdb: w={} h={} (tile grid)",
        ctx.chipdb().width(),
        ctx.chipdb().height()
    ));
    summary.push(format!(
        "network: nodes={} pipes={} width={} height={} origin=({},{})",
        network.num_nodes(),
        network.num_pipes(),
        network.width,
        network.height,
        network.x0,
        network.y0,
    ));

    // Count cells in design by bucket.
    let mut design_by_bucket: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    // (total, with_bel, locked)
    let mut total_cells = 0usize;
    let mut cells_with_bel = 0usize;
    let mut locked_cells = 0usize;
    for (cell_id, cell) in ctx.design.iter_alive_cells() {
        total_cells += 1;
        let bucket = ctx.name_of(ctx.resolve_bucket(cell.cell_type)).to_string();
        let has_bel = cell.bel.is_some();
        let locked = cell.bel_strength.is_locked();
        if has_bel {
            cells_with_bel += 1;
        }
        if locked {
            locked_cells += 1;
        }
        let entry = design_by_bucket.entry(bucket).or_insert((0, 0, 0));
        entry.0 += 1;
        if has_bel {
            entry.1 += 1;
        }
        if locked {
            entry.2 += 1;
        }
        let _ = cell_id;
    }

    summary.push(String::new());
    summary.push("=== Design cell counts ===".to_string());
    summary.push(format!("total alive cells: {}", total_cells));
    summary.push(format!("cells with BEL assigned: {}", cells_with_bel));
    summary.push(format!("cells with LOCKED bel: {}", locked_cells));
    summary.push(format!(
        "{:<12} {:>6} {:>6} {:>6}",
        "bucket", "total", "w_bel", "locked"
    ));
    for (b, (tot, wb, lk)) in &design_by_bucket {
        summary.push(format!("{:<12} {:>6} {:>6} {:>6}", b, tot, wb, lk));
    }

    // Count movable cells by bucket (the subset the placer touches).
    let mut movable_by_bucket: BTreeMap<String, usize> = BTreeMap::new();
    for &b in cell_buckets {
        *movable_by_bucket
            .entry(ctx.name_of(b).to_string())
            .or_insert(0) += 1;
    }
    summary.push(String::new());
    summary.push("=== Movable cells (placer sees these) ===".to_string());
    summary.push(format!("n_movable: {}", idx_to_cell.len()));
    for (b, c) in &movable_by_bucket {
        summary.push(format!("{:<12} {:>6}", b, c));
    }

    // Chipdb BEL capacity per bucket (from type_aware).
    summary.push(String::new());
    summary.push("=== Chipdb BEL capacity (from TypeAwarePlacement) ===".to_string());
    for (bucket, cap_map) in &type_aware.tile_capacity {
        let bucket_name = ctx.name_of(*bucket).to_string();
        let n_tiles = cap_map.len();
        let total_bels: u32 = cap_map.values().sum();
        let need = movable_by_bucket.get(&bucket_name).copied().unwrap_or(0);
        summary.push(format!(
            "{:<12} tiles={:>5}  total_bels={:>8}  movable_need={:>5}  ratio={:.6}",
            bucket_name,
            n_tiles,
            total_bels,
            need,
            need as f64 / total_bels.max(1) as f64,
        ));
    }

    // IO / fixed cells positions.
    let mut fixed_rows: Vec<FixedCellRow> = Vec::new();
    let mut io_xs = Vec::<i32>::new();
    let mut io_ys = Vec::<i32>::new();
    for (cell_id, cell_raw) in ctx.design.iter_alive_cells() {
        let locked = cell_raw.bel_strength.is_locked();
        if !locked {
            continue;
        }
        let Some(bel) = cell_raw.bel else { continue };
        let loc = ctx.bel(bel).loc();
        let bucket = ctx
            .name_of(ctx.resolve_bucket(cell_raw.cell_type))
            .to_string();
        let name = ctx.name_of(cell_raw.name).to_string();
        // Fanout: max of ports that resolve to a net with users.
        let mut fanout = 0u32;
        let cell_view = ctx.cell(cell_id);
        for pin in cell_view.ports() {
            if let Some(net_id) = cell_view.port_net(pin.port) {
                let net = ctx.design.net(net_id);
                let f = net.num_users() as u32;
                if f > fanout {
                    fanout = f;
                }
            }
        }
        fixed_rows.push((name, bucket, loc.x, loc.y, fanout));
        io_xs.push(loc.x);
        io_ys.push(loc.y);
    }

    if !io_xs.is_empty() {
        let mnx = *io_xs.iter().min().unwrap();
        let mxx = *io_xs.iter().max().unwrap();
        let mny = *io_ys.iter().min().unwrap();
        let mxy = *io_ys.iter().max().unwrap();
        summary.push(String::new());
        summary.push("=== Fixed/locked cell positions (IOs and locked cells) ===".to_string());
        summary.push(format!("n_fixed: {}", io_xs.len()));
        summary.push(format!(
            "BB: x=[{},{}] w={}  y=[{},{}] h={}",
            mnx,
            mxx,
            mxx - mnx,
            mny,
            mxy,
            mxy - mny
        ));
        summary.push(format!(
            "chip frac: w={:.2}%  h={:.2}%",
            100.0 * (mxx - mnx) as f64 / ctx.chipdb().width().max(1) as f64,
            100.0 * (mxy - mny) as f64 / ctx.chipdb().height().max(1) as f64,
        ));

        // Histogram of IO positions by chip quadrant.
        let cx = ctx.chipdb().width() / 2;
        let cy = ctx.chipdb().height() / 2;
        let (mut q00, mut q10, mut q01, mut q11) = (0usize, 0usize, 0usize, 0usize);
        for (x, y) in io_xs.iter().zip(&io_ys) {
            match (*x < cx, *y < cy) {
                (true, true) => q00 += 1,
                (false, true) => q10 += 1,
                (true, false) => q01 += 1,
                (false, false) => q11 += 1,
            }
        }
        summary.push(format!(
            "quadrant counts (chip-center split): SW={} SE={} NW={} NE={}",
            q00, q10, q01, q11
        ));

        // Edge count: IOs within 5% of any edge.
        let ew = (ctx.chipdb().width() as f64 * 0.05).round() as i32;
        let eh = (ctx.chipdb().height() as f64 * 0.05).round() as i32;
        let edge = io_xs
            .iter()
            .zip(&io_ys)
            .filter(|(x, y)| {
                **x <= ew
                    || **x >= ctx.chipdb().width() - ew
                    || **y <= eh
                    || **y >= ctx.chipdb().height() - eh
            })
            .count();
        summary.push(format!("near chip edge (<5%): {}/{}", edge, io_xs.len()));
    }

    // Per-net: fixed-pin presence.
    let mut n_nets_total = 0usize;
    let mut n_nets_with_fixed = 0usize;
    let mut fanout_hist: BTreeMap<u32, usize> = BTreeMap::new();
    for (_, net) in ctx.design.iter_alive_nets() {
        n_nets_total += 1;
        let fanout = net.num_users() as u32;
        let bucket_key = match fanout {
            0 => 0,
            1 => 1,
            2 => 2,
            3..=5 => 5,
            6..=20 => 20,
            21..=50 => 50,
            51..=200 => 200,
            _ => 10_000,
        };
        *fanout_hist.entry(bucket_key).or_insert(0) += 1;
        // Fixed pin iff driver is locked/IO or any user is locked/IO.
        let mut has_fixed = false;
        if let Some(drv) = net.driver() {
            if ctx.design.cell(drv.cell).bel_strength.is_locked() {
                has_fixed = true;
            }
        }
        if !has_fixed {
            for user in net.users() {
                if ctx.design.cell(user.cell).bel_strength.is_locked() {
                    has_fixed = true;
                    break;
                }
            }
        }
        if has_fixed {
            n_nets_with_fixed += 1;
        }
    }
    summary.push(String::new());
    summary.push("=== Net summary ===".to_string());
    summary.push(format!("total alive nets: {}", n_nets_total));
    summary.push(format!(
        "nets with fixed pin: {} ({:.1}%)",
        n_nets_with_fixed,
        100.0 * n_nets_with_fixed as f64 / n_nets_total.max(1) as f64
    ));
    summary.push("fanout histogram (upper bucket bound):".to_string());
    for (b, c) in &fanout_hist {
        summary.push(format!("  <={:<5}  {:>5}", b, c));
    }

    (summary, fixed_rows)
}

pub(super) fn collect_cell_metadata(
    ctx: &Context,
    cell_net_map: &CellNetMap,
    net_infos: &[NetInfo],
    idx_to_cell: &[CellId],
) -> Vec<(usize, String, String, u32, u32, u32, bool)> {
    let mut out = Vec::with_capacity(idx_to_cell.len());
    for (ci, &cell_id) in idx_to_cell.iter().enumerate() {
        let cell = ctx.design.cell(cell_id);
        let cell_name = ctx.name_of(cell.name).to_string();
        let bucket = ctx.name_of(ctx.resolve_bucket(cell.cell_type)).to_string();
        let cell_nets = &cell_net_map.map[ci];
        let n_nets = cell_nets.len() as u32;
        let mut max_fan = 0u32;
        let mut tot_fan = 0u32;
        let mut has_fixed = false;
        for &(net_idx, _) in cell_nets {
            let info = &net_infos[net_idx];
            let fan = info.pins.len().saturating_sub(1) as u32;
            if fan > max_fan {
                max_fan = fan;
            }
            tot_fan += fan;
            if info.has_fixed_pin {
                has_fixed = true;
            }
        }
        out.push((ci, cell_name, bucket, n_nets, max_fan, tot_fan, has_fixed));
    }
    out
}

pub(super) fn per_net_hpwl(
    net_infos: &[NetInfo],
    network: &PipeNetwork,
) -> (Vec<String>, Vec<u32>, Vec<f64>) {
    let n = net_infos.len();
    let mut names = Vec::with_capacity(n);
    let mut fanout = Vec::with_capacity(n);
    let mut hpwl = Vec::with_capacity(n);
    for info in net_infos {
        names.push(info.debug_name.to_string());
        fanout.push(info.pins.len().saturating_sub(1) as u32);
        if info.pins.is_empty() {
            hpwl.push(0.0);
            continue;
        }
        let first = &network.nodes[info.pins[0].node];
        let (mut mnx, mut mxx) = (first.tile_x, first.tile_x);
        let (mut mny, mut mxy) = (first.tile_y, first.tile_y);
        for pin in info.pins.iter().skip(1) {
            let node = &network.nodes[pin.node];
            if node.tile_x < mnx {
                mnx = node.tile_x;
            }
            if node.tile_x > mxx {
                mxx = node.tile_x;
            }
            if node.tile_y < mny {
                mny = node.tile_y;
            }
            if node.tile_y > mxy {
                mxy = node.tile_y;
            }
        }
        hpwl.push((mxx - mnx) as f64 + (mxy - mny) as f64);
    }
    (names, fanout, hpwl)
}
