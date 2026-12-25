use faer::sparse::{SparseColMat, Triplet};
use rustc_hash::FxHashMap;

use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::analytic::NetFilter;
use crate::placer::PlacerError;

use super::timing::TimingWeights;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Endpoint {
    Row(u32),
    Fixed { x: i32, y: i32 },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct FixedPull {
    pub x: i32,
    pub y: i32,
    pub weight: f64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct NetStats {
    pub cliques: usize,
    pub stars: usize,
    pub skipped_constant: usize,
    pub skipped_global: usize,
    pub clique_weight: f64,
    pub star_weight: f64,
    pub connection_weight: f64,
}

/// Symmetric row-row trip weights `a` and per-row pulls toward fixed cells.
pub(super) struct Interaction {
    pub a: SparseColMat<usize, f64>,
    pub fixed: Vec<Vec<FixedPull>>,
    pub stats: NetStats,
}

impl Interaction {
    /// The same trips between merged rows; `merged_row[i]` is the new row of old row `i`.
    pub fn merged(&self, merged_row: &[u32], rows: usize) -> Result<Self, PlacerError> {
        let a = self.a.as_ref();
        let mut pair: FxHashMap<(u32, u32), f64> = FxHashMap::default();
        let mut fixed = vec![Vec::new(); rows];
        for (j, &to) in merged_row.iter().enumerate() {
            for (&i, &w) in a.row_idx_of_col_raw(j).iter().zip(a.val_of_col(j)) {
                *pair.entry((merged_row[i], to)).or_default() += w;
            }
            fixed[to as usize].extend_from_slice(&self.fixed[j]);
        }
        Ok(Self {
            a: trip_matrix(pair, rows)?,
            fixed,
            stats: self.stats,
        })
    }
}

fn trip_matrix(
    pair: FxHashMap<(u32, u32), f64>,
    rows: usize,
) -> Result<SparseColMat<usize, f64>, PlacerError> {
    let triplets: Vec<Triplet<usize, usize, f64>> = pair
        .into_iter()
        .map(|((i, j), w)| Triplet::new(i as usize, j as usize, w))
        .collect();
    SparseColMat::try_new_from_triplets(rows, rows, &triplets)
        .map_err(|e| PlacerError::PlacementFailed(format!("land_use interaction matrix: {e:?}")))
}

fn drives_global(ctx: &Context, cell: CellId) -> bool {
    match ctx.design.cell(cell).bel {
        Some(bel) => ctx.bel_global_buf(bel),
        None => ctx
            .bucket_bel_list(ctx.resolve_bucket(ctx.design.cell(cell).cell_type))
            .first()
            .is_some_and(|&bel| ctx.bel_global_buf(bel)),
    }
}

fn endpoint(
    ctx: &Context,
    cell_row: &FxHashMap<CellId, u32>,
    cell: CellId,
) -> Result<Endpoint, PlacerError> {
    if let Some(&row) = cell_row.get(&cell) {
        return Ok(Endpoint::Row(row));
    }
    let info = ctx.design.cell(cell);
    if let Some(&row) = info.cluster.and_then(|root| cell_row.get(&root)) {
        return Ok(Endpoint::Row(row));
    }
    let bel = info.bel.ok_or_else(|| {
        PlacerError::PlacementFailed(format!(
            "land_use: cell {} is neither movable nor bound",
            ctx.name_of(info.name)
        ))
    })?;
    let loc = ctx.bel(bel).loc();
    Ok(Endpoint::Fixed { x: loc.x, y: loc.y })
}

/// Expands nets with at most `clique_max_pins` endpoints as cliques of weight `1/(k-1)` and
/// larger ones as driver stars whose total weight equals that of the largest clique.
/// Skips GND, VCC and global-buffer nets. `timing` scales whole nets or adds trips to single connections.
pub(super) fn build(
    ctx: &Context,
    cell_row: &FxHashMap<CellId, u32>,
    rows: usize,
    clique_max_pins: usize,
    timing: Option<&TimingWeights>,
) -> Result<Interaction, PlacerError> {
    let star_total = clique_max_pins as f64 / 2.0;
    let filter = NetFilter::default();
    let mut pair: FxHashMap<(u32, u32), f64> = FxHashMap::default();
    let mut fixed: Vec<Vec<FixedPull>> = vec![Vec::new(); rows];
    let mut stats = NetStats::default();
    let mut connections: Vec<(Endpoint, Endpoint, f64)> = Vec::new();
    let mut link = |p: Endpoint, q: Endpoint, w: f64| match (p, q) {
        (Endpoint::Row(i), Endpoint::Row(j)) => {
            *pair.entry((i, j)).or_default() += w;
            *pair.entry((j, i)).or_default() += w;
        }
        (Endpoint::Row(i), Endpoint::Fixed { x, y })
        | (Endpoint::Fixed { x, y }, Endpoint::Row(i)) => {
            fixed[i as usize].push(FixedPull { x, y, weight: w });
        }
        (Endpoint::Fixed { .. }, Endpoint::Fixed { .. }) => {}
    };
    for (net_id, net) in ctx.design.iter_alive_nets() {
        let Some(driver) = net.driver() else { continue };
        if filter.should_skip(ctx, net_id) {
            stats.skipped_constant += 1;
            continue;
        }
        if drives_global(ctx, driver.cell) {
            stats.skipped_global += 1;
            continue;
        }
        let driver_end = endpoint(ctx, cell_row, driver.cell)?;
        let mut sinks: Vec<Endpoint> = Vec::new();
        for user in net.users().iter().filter(|u| u.is_connected()) {
            let end = endpoint(ctx, cell_row, user.cell)?;
            if end != driver_end {
                sinks.push(end);
            }
        }
        sinks.sort_unstable();
        sinks.dedup();
        let k = sinks.len() + 1;
        if k < 2 {
            continue;
        }
        let net_scale = timing.map_or(1.0, |t| t.net_scale(net_id));
        if k <= clique_max_pins {
            let w = net_scale / (k - 1) as f64;
            let ends: Vec<Endpoint> = std::iter::once(driver_end).chain(sinks).collect();
            for p in 0..k {
                for q in p + 1..k {
                    link(ends[p], ends[q], w);
                }
            }
            stats.cliques += 1;
            stats.clique_weight += w * (k * (k - 1) / 2) as f64;
        } else {
            let w = net_scale * star_total / (k - 1) as f64;
            for &s in &sinks {
                link(driver_end, s, w);
            }
            stats.stars += 1;
            stats.star_weight += net_scale * star_total;
        }
        if let Some(TimingWeights::PerConnection { urgency, .. }) = timing {
            for &(user, urgency) in urgency.get(&net_id).into_iter().flatten() {
                let end = endpoint(ctx, cell_row, user)?;
                if end != driver_end {
                    connections.push((driver_end, end, urgency));
                }
            }
        }
    }
    let total_urgency: f64 = connections.iter().map(|&(_, _, urgency)| urgency).sum();
    if let Some(TimingWeights::PerConnection { share, .. }) = timing.filter(|_| total_urgency > 0.0)
    {
        stats.connection_weight = share * (stats.clique_weight + stats.star_weight);
        for (driver, sink, urgency) in connections {
            link(
                driver,
                sink,
                urgency / total_urgency * stats.connection_weight,
            );
        }
    }
    Ok(Interaction {
        a: trip_matrix(pair, rows)?,
        fixed,
        stats,
    })
}
