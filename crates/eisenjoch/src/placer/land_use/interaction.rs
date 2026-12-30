use faer::sparse::{SparseColMat, SparseColMatRef, SymbolicSparseColMat, Triplet};
use rustc_hash::FxHashMap;

use crate::context::Context;
use crate::netlist::{CellId, NetId};
use crate::placer::analytic::NetFilter;
use crate::placer::PlacerError;

use super::timing::TimedSink;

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

/// The place of the trips from row `i` to row `j` among the values of `a`.
fn entry(a: SparseColMatRef<'_, usize, f64>, i: u32, j: u32) -> usize {
    let column = a.row_idx_of_col_raw(j as usize);
    let place = column
        .binary_search(&(i as usize))
        .expect("a net links the rows of its driver and its sinks");
    a.col_range(j as usize).start + place
}

/// Contracts original rows to merged rows. The matrix pattern is fixed, so only the trips are summed anew.
pub(super) struct RowMerge {
    /// The merged row of each original row.
    pub row: Vec<u32>,
    pattern: SymbolicSparseColMat<usize>,
    entry_of: Vec<usize>,
}

impl RowMerge {
    pub fn new(row: Vec<u32>, rows: usize, a: SparseColMatRef<'_, usize, f64>) -> Self {
        let merged: Vec<(u32, u32)> = row
            .iter()
            .enumerate()
            .flat_map(|(j, &to)| {
                a.row_idx_of_col_raw(j)
                    .iter()
                    .map(|&i| (to, row[i]))
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut entries = merged.clone();
        entries.sort_unstable();
        entries.dedup();
        let entry_of = merged
            .iter()
            .map(|entry| entries.binary_search(entry).expect("every entry is listed"))
            .collect();
        let column_starts = (0..=rows)
            .map(|j| entries.partition_point(|&(to, _)| (to as usize) < j))
            .collect();
        let row_indices = entries.iter().map(|&(_, from)| from as usize).collect();
        Self {
            row,
            pattern: SymbolicSparseColMat::new_checked(
                rows,
                rows,
                column_starts,
                None,
                row_indices,
            ),
            entry_of,
        }
    }

    /// The same trips between merged rows.
    pub fn merge(&self, inter: &Interaction) -> Interaction {
        let trips = inter.a.val();
        assert_eq!(
            trips.len(),
            self.entry_of.len(),
            "the rows were merged on another matrix pattern"
        );
        let mut merged = vec![0.0; self.pattern.compute_nnz()];
        for (&entry, &w) in self.entry_of.iter().zip(trips) {
            merged[entry] += w;
        }
        let mut fixed = vec![Vec::new(); self.pattern.ncols()];
        for (pulls, &to) in inter.fixed.iter().zip(&self.row) {
            fixed[to as usize].extend_from_slice(pulls);
        }
        Interaction {
            a: SparseColMat::new(self.pattern.clone(), merged),
            fixed,
            stats: inter.stats,
        }
    }
}

/// Where the trips of one connection go.
#[derive(Clone, Copy)]
enum Pull {
    /// Both symmetric entries of the trip matrix.
    Rows([usize; 2]),
    Fixed {
        row: u32,
        x: i32,
        y: i32,
    },
    BetweenFixed,
}

/// The wirelength trips and the timed connections that add to them.
pub(super) struct ConnectionTrips {
    wirelength: Interaction,
    /// The index of each pulling connection among the timed sinks, and its pull.
    pulls: Vec<(usize, Pull)>,
    damped: bool,
    previous: Option<Vec<f64>>,
}

impl ConnectionTrips {
    /// `damped` averages the relative trips of each connection with those of the call before.
    pub fn new(
        ctx: &Context,
        cell_row: &FxHashMap<CellId, u32>,
        wirelength: Interaction,
        sinks: &[TimedSink],
        damped: bool,
    ) -> Result<Self, PlacerError> {
        let filter = NetFilter::default();
        let a = wirelength.a.as_ref();
        let mut pulls = Vec::new();
        for (index, s) in sinks.iter().enumerate() {
            if filter.should_skip(ctx, s.sink.net) || drives_global(ctx, s.driver) {
                continue;
            }
            let driver = endpoint(ctx, cell_row, s.driver)?;
            let user = endpoint(ctx, cell_row, s.user)?;
            if driver == user {
                continue;
            }
            let pull = match (driver, user) {
                (Endpoint::Row(i), Endpoint::Row(j)) => {
                    Pull::Rows([entry(a, i, j), entry(a, j, i)])
                }
                (Endpoint::Row(row), Endpoint::Fixed { x, y })
                | (Endpoint::Fixed { x, y }, Endpoint::Row(row)) => Pull::Fixed { row, x, y },
                (Endpoint::Fixed { .. }, Endpoint::Fixed { .. }) => Pull::BetweenFixed,
            };
            pulls.push((index, pull));
        }
        Ok(Self {
            wirelength,
            pulls,
            damped,
            previous: None,
        })
    }

    /// Adds trips in proportion to `urgency`, by timed sink, that weigh `share` times the wirelength trips.
    pub fn weigh(&mut self, share: f64, urgency: &[f64]) -> Interaction {
        let mut a = self.wirelength.a.clone();
        let mut fixed = self.wirelength.fixed.clone();
        let mut stats = self.wirelength.stats;
        let total: f64 = self.pulls.iter().map(|&(sink, _)| urgency[sink]).sum();
        if total > 0.0 {
            let mut relative: Vec<f64> = self
                .pulls
                .iter()
                .map(|&(sink, _)| urgency[sink] / total)
                .collect();
            if self.damped {
                if let Some(previous) = &self.previous {
                    for (new, old) in relative.iter_mut().zip(previous) {
                        *new = 0.5 * old + 0.5 * *new;
                    }
                }
                self.previous = Some(relative.clone());
            }
            stats.connection_weight = share * (stats.clique_weight + stats.star_weight);
            let trips = a.val_mut();
            for (&(_, pull), relative) in self.pulls.iter().zip(relative) {
                let weight = relative * stats.connection_weight;
                match pull {
                    Pull::Rows(entries) => entries.iter().for_each(|&e| trips[e] += weight),
                    Pull::Fixed { row, x, y } => {
                        fixed[row as usize].push(FixedPull { x, y, weight });
                    }
                    Pull::BetweenFixed => {}
                }
            }
        }
        Interaction { a, fixed, stats }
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
/// Skips GND, VCC and global-buffer nets. `net_scale` multiplies the trips of each net.
pub(super) fn build(
    ctx: &Context,
    cell_row: &FxHashMap<CellId, u32>,
    rows: usize,
    clique_max_pins: usize,
    net_scale: Option<&FxHashMap<NetId, f64>>,
) -> Result<Interaction, PlacerError> {
    let star_total = clique_max_pins as f64 / 2.0;
    let filter = NetFilter::default();
    let mut pair: FxHashMap<(u32, u32), f64> = FxHashMap::default();
    let mut fixed: Vec<Vec<FixedPull>> = vec![Vec::new(); rows];
    let mut stats = NetStats::default();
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
        let net_scale = net_scale.map_or(1.0, |scale| scale[&net_id]);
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
    }
    Ok(Interaction {
        a: trip_matrix(pair, rows)?,
        fixed,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    /// Rows 0-1-2 in a chain of unit trips, and a fixed cell that pulls row 2.
    fn chain() -> Interaction {
        let pair = [(0, 1), (1, 0), (1, 2), (2, 1)].map(|ends| (ends, 1.0));
        let pull = FixedPull {
            x: 5,
            y: 6,
            weight: 1.0,
        };
        Interaction {
            a: trip_matrix(pair.into_iter().collect(), 3).unwrap(),
            fixed: vec![vec![], vec![], vec![pull]],
            stats: NetStats {
                clique_weight: 8.0,
                ..NetStats::default()
            },
        }
    }

    fn trips(inter: &Interaction, i: u32, j: u32) -> f64 {
        inter.a.val()[entry(inter.a.as_ref(), i, j)]
    }

    #[rstest]
    #[case::undamped(false, [1.0, 1.0 + 6.0, 2.0])]
    #[case::damped_half_way(true, [1.0 + 4.0, 1.0 + 3.0, 1.0])]
    fn a_new_urgency_moves_the_connection_trips(#[case] damped: bool, #[case] weights: [f64; 3]) {
        let wirelength = chain();
        let a = wirelength.a.as_ref();
        let (row, x, y) = (2, 5, 6);
        let mut connections = ConnectionTrips {
            pulls: vec![
                (0, Pull::Rows([entry(a, 0, 1), entry(a, 1, 0)])),
                (2, Pull::Rows([entry(a, 1, 2), entry(a, 2, 1)])),
                (3, Pull::Fixed { row, x, y }),
            ],
            wirelength,
            damped,
            previous: None,
        };
        let first = connections.weigh(1.0, &[5.0, 7.0, 0.0, 0.0]);
        assert_eq!([trips(&first, 0, 1), trips(&first, 2, 1)], [9.0, 1.0]);
        let second = connections.weigh(1.0, &[0.0, 7.0, 3.0, 1.0]);
        assert_eq!(second.a.compute_nnz(), 4);
        assert_eq!(
            [
                trips(&second, 1, 0),
                trips(&second, 1, 2),
                second.fixed[2][1].weight
            ],
            weights
        );
    }

    #[test]
    fn merged_rows_carry_the_trips_of_their_members() {
        let inter = chain();
        let merged = RowMerge::new(vec![1, 0, 1], 2, inter.a.as_ref()).merge(&inter);
        assert_eq!([trips(&merged, 0, 1), trips(&merged, 1, 0)], [2.0, 2.0]);
        assert_eq!(merged.a.compute_nnz(), 2);
        assert_eq!([merged.fixed[0].len(), merged.fixed[1].len()], [0, 1]);
    }
}
