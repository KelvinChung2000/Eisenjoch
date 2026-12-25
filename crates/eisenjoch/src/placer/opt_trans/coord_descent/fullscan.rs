//! The Jacobi sweep: every cell ranks the whole grid against the frozen field,
//! softened by a softmin, and all cells move at once.

use std::convert::Infallible;
use std::sync::OnceLock;

use rayon::prelude::*;

use super::dist_cache::DistCache;
use super::evaluate::NetCostModel;
use super::recorder::PlateauStat;
use super::sweep::{SweepInputs, SweepState};
use crate::placer::opt_trans::config::CommitOrder;
use crate::placer::opt_trans::legality::{CellValidityMask, MuxSlotTracker};
use crate::placer::opt_trans::network::{PipeNetwork, Tile};
use crate::speculation::speculate_round;

/// Ranked candidates kept per probe, walked in order when the primary pick is
/// rejected.
const PROBE_TOPK: usize = 8;

/// Online log-sum-exp softmin: weights `exp(-theta · (cost − lowest))`,
/// rescaling the sums when the lowest cost drops so `exp()` stays in [0, 1].
/// Also ranks the cheapest tiles.
#[derive(Clone, Copy, Debug)]
pub(super) struct SoftminAccumulator {
    /// Stands in until a finite cost is observed.
    start: Tile,
    theta: f64,
    weight: f64,
    weighted_x: f64,
    weighted_y: f64,
    /// Ascending by cost, ties in observation order.
    ranked: [(f64, Tile); PROBE_TOPK],
    n_ranked: usize,
}

impl SoftminAccumulator {
    pub(super) fn new(theta: f64, start: Tile) -> Self {
        Self {
            start,
            theta,
            weight: 0.0,
            weighted_x: 0.0,
            weighted_y: 0.0,
            ranked: [(f64::INFINITY, start); PROBE_TOPK],
            n_ranked: 0,
        }
    }

    pub(super) fn ranked(&self) -> &[(f64, Tile)] {
        &self.ranked[..self.n_ranked]
    }

    #[inline]
    pub(super) fn observe(&mut self, tile: Tile, cost: f64) {
        if !cost.is_finite() {
            return;
        }
        let lowest_before = self.ranked[0].0;
        self.rank(tile, cost);
        if cost < lowest_before && lowest_before.is_finite() {
            let scale = (-self.theta * (lowest_before - cost)).exp();
            self.weight *= scale;
            self.weighted_x *= scale;
            self.weighted_y *= scale;
        }
        let weight = (-self.theta * (cost - self.ranked[0].0)).exp();
        if weight > 0.0 {
            self.weight += weight;
            self.weighted_x += weight * f64::from(tile.0);
            self.weighted_y += weight * f64::from(tile.1);
        }
    }

    #[inline]
    fn rank(&mut self, tile: Tile, cost: f64) {
        let mut slot = if self.n_ranked < PROBE_TOPK {
            self.n_ranked += 1;
            self.n_ranked - 1
        } else if cost < self.ranked[PROBE_TOPK - 1].0 {
            PROBE_TOPK - 1
        } else {
            return;
        };
        while slot > 0 && self.ranked[slot - 1].0 > cost {
            self.ranked[slot] = self.ranked[slot - 1];
            slot -= 1;
        }
        self.ranked[slot] = (cost, tile);
    }

    pub(super) fn argmin(&self) -> Tile {
        self.ranked().first().map_or(self.start, |&(_, tile)| tile)
    }

    /// The argmin if no probe was finite or the weights underflowed.
    pub(super) fn softmin(&self) -> (f64, f64) {
        if self.weight > 0.0 {
            (self.weighted_x / self.weight, self.weighted_y / self.weight)
        } else {
            let (x, y) = self.argmin();
            (f64::from(x), f64::from(y))
        }
    }

    /// The argmin when the softmin is off or its tile is invalid for this cell.
    fn primary(&self, cell: usize, validity: &CellValidityMask, network: &PipeNetwork) -> Tile {
        if self.theta <= 0.0 {
            return self.argmin();
        }
        let tile = network.node_xy(network.nearest_node(self.softmin()));
        if validity.is_valid(cell, tile) {
            tile
        } else {
            self.argmin()
        }
    }
}

/// Ranks every tile that has an output-mux slot for `cell`, which sits on `from`.
pub(super) fn probe_grid(
    model: &NetCostModel<'_>,
    mux_tracker: &MuxSlotTracker,
    cell: usize,
    from: Tile,
    theta: f64,
) -> SoftminAccumulator {
    let network = model.network;
    let mut ranking = SoftminAccumulator::new(theta, from);
    let mut probe = |tile: Tile| {
        if mux_tracker.would_fit(cell, from, tile) {
            ranking.observe(tile, model.cost(cell, tile));
        }
    };
    if let Some(nodes) = sparse_candidates(model, cell) {
        for node in nodes {
            probe(network.node_xy(node as usize));
        }
    } else {
        for y in 0..network.height {
            for x in 0..network.width {
                probe((x, y));
            }
        }
    }
    ranking
}

/// A missing label on any priced net makes a candidate infinite, so the sparsest
/// such row bounds the search. `None` when sorting it costs more than scanning
/// the grid. Row-major order preserves ties, ranking and softmin rounding.
fn sparse_candidates(model: &NetCostModel<'_>, cell: usize) -> Option<Vec<u32>> {
    let NetCostModel {
        net_infos,
        dist_cache,
        network,
        ..
    } = *model;
    if dist_cache.is_analytic() {
        return None;
    }
    let row = model.cell_nets[cell]
        .iter()
        .filter(|&&(_, pin_idx)| model.is_priced_by_labels(pin_idx))
        .filter(|&&(net_idx, pin_idx)| {
            let pin = &net_infos[net_idx].pins[pin_idx];
            model.label_offset(pin).is_none()
        })
        .map(|&(net_idx, _)| &dist_cache.rows[net_idx])
        .min_by_key(|row| row.len())?;
    let sort_cost = row.capacity() + row.len() * row.len().max(1).ilog2() as usize;
    if sort_cost >= network.num_nodes() {
        return None;
    }
    let mut nodes: Vec<u32> = row.keys().copied().collect();
    nodes.sort_unstable();
    Some(nodes)
}

/// The tiles one cell will try, fixed before any commit so that commits can run
/// in a set order.
struct CellPlan {
    from: Tile,
    primary: Tile,
    ranking: SoftminAccumulator,
}

impl CellPlan {
    fn candidates(&self) -> impl Iterator<Item = Tile> + '_ {
        let ranked = self.ranking.ranked().iter().map(|&(_, tile)| tile);
        std::iter::once(self.primary).chain(ranked.filter(|&tile| tile != self.primary))
    }
}

/// Every cell finds its best tile against the frozen field, then all move at
/// once, damped so cells competing for a region compromise. Only the output-mux
/// occupancy is live.
pub(super) fn place_dcd_sweep(
    inputs: &SweepInputs<'_>,
    state: SweepState<'_>,
    dist_cache: &DistCache,
    theta: f64,
) -> usize {
    let SweepInputs {
        cell_nets,
        network,
        cfg,
        validity,
        mux_tracker,
        ..
    } = *inputs;
    let alpha = cfg.jacobi_alpha.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return 0;
    }
    let SweepState {
        net_infos,
        positions,
        mut recorder,
    } = state;
    let n_cells = positions.len();
    let model = inputs.cost_model(net_infos, dist_cache);

    let plateaus: Option<Vec<OnceLock<PlateauStat>>> = recorder
        .is_some()
        .then(|| (0..n_cells).map(|_| OnceLock::new()).collect());
    let plan_cell = |cell: usize| -> Option<CellPlan> {
        if cell_nets[cell].is_empty() {
            return None;
        }
        let from = positions.tile(cell);
        if let Some(plateaus) = &plateaus {
            let plateau = model.plateau(cell, |tile| mux_tracker.would_fit(cell, from, tile));
            plateaus[cell]
                .set(plateau)
                .expect("a sweep plans each cell once");
        }
        let ranking = probe_grid(&model, mux_tracker, cell, from, theta);
        Some(CellPlan {
            from,
            primary: ranking.primary(cell, validity, network),
            ranking,
        })
    };
    let damped = |from: i32, to: i32| {
        (alpha * f64::from(to) + (1.0 - alpha) * f64::from(from)).round() as i32
    };
    let commit_cell = |cell: usize, plan: Option<CellPlan>| -> Option<Tile> {
        let plan = plan?;
        let from = plan.from;
        let to = plan
            .candidates()
            .map(|to| (damped(from.0, to.0), damped(from.1, to.1)))
            .take_while(|&to| to != from)
            .find(|&to| validity.is_valid(cell, to) && mux_tracker.try_commit(cell, from, to));
        to
    };

    let moves: Vec<Option<Tile>> = match cfg.commit_order {
        CommitOrder::Racing => (0..n_cells)
            .into_par_iter()
            .map(|cell| commit_cell(cell, plan_cell(cell)))
            .collect(),
        CommitOrder::ByCell { chunk } => {
            let chunk = chunk.min(n_cells);
            let mut moves = Vec::with_capacity(n_cells);
            for start in (0..n_cells).step_by(chunk) {
                let Ok(()) = speculate_round(
                    &mut moves,
                    (start..(start + chunk).min(n_cells)).collect(),
                    |_, cell| (cell, plan_cell(cell)),
                    |moves, (cell, plan)| {
                        moves.push(commit_cell(cell, plan));
                        Ok::<(), Infallible>(())
                    },
                );
            }
            moves
        }
    };

    let mut moved = 0;
    for (cell, to) in moves.into_iter().enumerate() {
        let Some(to) = to else { continue };
        if let Some(recorder) = &mut recorder {
            recorder.record_move(positions.tile(cell), to);
        }
        positions.set_tile(cell, to);
        moved += 1;
    }
    if let (Some(recorder), Some(plateaus)) = (recorder, plateaus) {
        let plateaus = plateaus.into_iter();
        recorder.record_plateaus(
            plateaus
                .map(|plateau| plateau.into_inner().unwrap_or_default())
                .collect(),
        );
        recorder.record_positions(positions);
    }
    moved
}
