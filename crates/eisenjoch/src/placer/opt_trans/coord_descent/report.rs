//! Log lines and opt-in checks of a running descent. No placement decision
//! reads them.

use rustc_hash::FxHashMap;

use super::bisection::bisect_2d;
use super::branch_bound::branch_and_bound;
use super::dist_cache::{manhattan, DistCache};
use super::evaluate::NetCostModel;
use super::net_info::NetInfo;
use super::recorder::write_lines;
use crate::context::Context;
use crate::placer::opt_trans::config::{OptTransPlacerCfg, TilePressureCfg};
use crate::placer::opt_trans::legality::CellValidityMask;
use crate::placer::opt_trans::network::{Pipe, PipeNetwork, Tile};
use crate::placer::opt_trans::positions::Positions;
use crate::placer::opt_trans::region_min::RegionMinPyramid;
use crate::placer::opt_trans::report::{mean, mebibytes};
use crate::placer::opt_trans::resistance::ResistanceModel;

const CONGESTED_UTIL: f64 = 0.5;
const SATURATED_UTIL: f64 = 0.9;
/// Cost differences below this are rounding noise.
const COST_TOLERANCE: f64 = 1e-9;

pub(super) fn positions_hash(positions: &Positions) -> u64 {
    let cells = positions.x.iter().zip(&positions.y);
    cells.fold(0u64, |hash, (x, y)| {
        hash.rotate_left(5)
            .wrapping_add(x.to_bits())
            .rotate_left(7)
            .wrapping_add(y.to_bits())
    })
}

/// Independent of the traversal order within a row.
pub(super) fn dist_cache_hash(dist_cache: &DistCache) -> u64 {
    dist_cache.rows.iter().fold(0u64, |hash, row| {
        let row_hash = row.iter().fold(0u64, |sum, (&node, &label)| {
            let entry =
                u64::from(node).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ u64::from(label.to_bits());
            sum.wrapping_add(entry)
        });
        hash.rotate_left(5).wrapping_add(row_hash)
    })
}

pub(super) fn f64s_hash(values: impl IntoIterator<Item = f64>) -> u64 {
    values.into_iter().fold(0u64, |hash, value| {
        hash.rotate_left(5).wrapping_add(value.to_bits())
    })
}

/// Resident set size of the process from `/proc`, where the system has one.
fn resident_mebibytes() -> Option<f64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))?;
    let kibibytes: usize = line.trim().trim_end_matches("kB").trim().parse().ok()?;
    Some(mebibytes(kibibytes * 1024))
}

pub(super) fn log_memory(outer: usize, phase: &str, dist_cache: &DistCache) {
    let rss = resident_mebibytes().map_or_else(|| "unknown".to_owned(), |mb| format!("{mb:.0}MB"));
    let (entries, capacity, bytes) = dist_cache.memory_stats();
    log::info!(
        "PHASE_MARK outer={outer} {phase} rss={rss} cache_entries={entries} cache_cap={capacity} cache_est_mb={:.0}",
        mebibytes(bytes),
    );
}

pub(super) fn static_memory(network: &PipeNetwork, validity: &CellValidityMask) {
    let adj = &network.flat_adjacency;
    let word_lists = [
        &adj.offsets,
        &adj.neighbors,
        &adj.pipe_idx,
        &adj.cost_int,
        &network.pipe_costs_int,
    ];
    let graph_bytes = word_lists.iter().map(|v| v.capacity() * 4).sum::<usize>()
        + adj.cost_f.capacity() * 4
        + (network.pipe_costs.capacity() + network.pipe_history.capacity()) * 8;
    log::info!(
        "MEM_STATIC: pipes={:.0}MB adjacency_and_costs={:.0}MB validity_mask={:.0}MB n_pipes={} n_edges={}",
        mebibytes(network.pipes.capacity() * size_of::<Pipe>()),
        mebibytes(graph_bytes),
        mebibytes(validity.heap_bytes()),
        network.pipes.len(),
        adj.neighbors.len(),
    );
}

/// Percentiles of `R_eff / base`. `benchmark/drivers/sweep_graph_models.py`
/// parses this line.
pub(super) fn resistance_percentiles(network: &PipeNetwork, model: &ResistanceModel, iter: usize) {
    let mut ratios: Vec<f64> = network
        .pipes
        .iter()
        .map(|pipe| model.effective_resistance(pipe) / pipe.base_resistance.max(1e-12))
        .collect();
    ratios.sort_by(f64::total_cmp);
    let n = ratios.len();
    let Some(&max) = ratios.last() else {
        return;
    };
    let quantile = |q: f64| ratios[((n as f64 * q) as usize).min(n - 1)];
    let above = |limit: f64| ratios.iter().filter(|&&ratio| ratio > limit).count();
    log::info!(
        "[diag] iter={iter} pipes={n} p50={:.4} p90={:.4} p99={:.4} max={max:.4} hot1.01={} hot1.2={} hot2={}",
        quantile(0.50),
        quantile(0.90),
        quantile(0.99),
        above(1.01),
        above(1.2),
        above(2.0),
    );
}

/// Confirms that cells start on tiles of their own kind, not in BRAM, DSP or IO
/// columns.
pub(super) fn cell_tile_types(ctx: &Context, network: &PipeNetwork, positions: &Positions) {
    let mut cells_by_type: FxHashMap<&str, usize> = FxHashMap::default();
    for position in positions.x.iter().copied().zip(positions.y.iter().copied()) {
        let tile = network.node_xy(network.nearest_node(position));
        *cells_by_type.entry(tile_type(ctx, tile)).or_default() += 1;
    }
    let mut most_cells_first: Vec<(&str, usize)> = cells_by_type.into_iter().collect();
    most_cells_first.sort_by_key(|&(name, cells)| (std::cmp::Reverse(cells), name));
    log::info!(
        "  Cell placement by tile type (iter 0, {} cells):",
        positions.len()
    );
    for (name, cells) in most_cells_first.iter().take(15) {
        log::info!("    {name}: {cells}");
    }
}

fn tile_type(ctx: &Context, (x, y): Tile) -> &str {
    ctx.chipdb().tile_type_name(ctx.chipdb().tile_by_xy(x, y))
}

/// Counts per bucket of `value <= largest`, as `label=count` pairs.
fn histogram(values: &[f64], buckets: &[(&str, f64)]) -> String {
    let mut counts = vec![0usize; buckets.len()];
    for &value in values {
        counts[buckets.partition_point(|&(_, largest)| largest < value)] += 1;
    }
    let pairs = buckets.iter().zip(counts);
    let pairs: Vec<String> = pairs
        .map(|((label, _), n)| format!("{label}={n}"))
        .collect();
    pairs.join(" ")
}

pub(super) fn pipe_congestion(network: &PipeNetwork) {
    let usable: Vec<&Pipe> = network.pipes.iter().filter(|p| p.capacity > 0.0).collect();
    let utils: Vec<f64> = usable.iter().map(|p| p.net_count / p.capacity).collect();
    let above = |limit: f64| utils.iter().filter(|&&util| util > limit).count();
    let used = above(0.0);
    let over: Vec<&Pipe> = usable
        .into_iter()
        .filter(|pipe| pipe.net_count > pipe.capacity)
        .collect();
    let excess: Vec<f64> = over.iter().map(|p| p.net_count - p.capacity).collect();
    let capacities: Vec<f64> = over.iter().map(|p| p.capacity).collect();
    let spans: Vec<f64> = over.iter().map(|p| f64::from(p.span())).collect();
    log::info!(
        "    Overflow: over={} ({:.1}% of used) avg_excess={:.2} max_excess={:.2}  excess_buckets: {}  by_cap: {}  by_span: {}",
        over.len(),
        100.0 * mean(over.len() as f64, used),
        mean(excess.iter().sum(), excess.len()),
        excess.iter().copied().fold(0.0, f64::max),
        histogram(&excess, &[("<=1", 1.0), ("1-5", 5.0), ("5-20", 20.0), (">20", f64::INFINITY)]),
        histogram(
            &capacities,
            &[("cap1", 1.0), ("cap2", 2.0), ("cap3-5", 5.0), ("cap>5", f64::INFINITY)],
        ),
        histogram(
            &spans,
            &[("s1", 1.0), ("s2-3", 3.0), ("s4-6", 6.0), ("s7-12", 12.0), ("s>12", f64::INFINITY)],
        ),
    );
    log::info!(
        "    Congestion: pipes={} used={used} congested(>50%)={} saturated(>90%)={} max_util={:.2} avg_util={:.4}",
        network.pipes.len(),
        above(CONGESTED_UTIL),
        above(SATURATED_UTIL),
        utils.iter().copied().fold(0.0, f64::max),
        mean(utils.iter().sum(), utils.len()),
    );
}

/// The five pipes furthest above capacity.
pub(super) fn hot_pipes(ctx: &Context, network: &PipeNetwork) {
    let excess = |pipe: &Pipe| pipe.net_count - pipe.capacity;
    let mut hottest: Vec<(usize, &Pipe)> = network
        .pipes
        .iter()
        .enumerate()
        .filter(|(_, pipe)| pipe.capacity > 0.0 && excess(pipe) > 0.0)
        .collect();
    hottest.sort_by(|(_, a), (_, b)| excess(b).total_cmp(&excess(a)));
    for (idx, pipe) in hottest.into_iter().take(5) {
        let from = network.node_xy(pipe.from as usize);
        let to = network.node_xy(pipe.to as usize);
        log::info!(
            "    HotPipe[{idx}]: excess={:.2} usage={:.2} cap={:.0} span={} endpoints={from:?}:{}<->{to:?}:{}",
            excess(pipe),
            pipe.net_count,
            pipe.capacity,
            pipe.span(),
            tile_type(ctx, from),
            tile_type(ctx, to),
        );
    }
}

pub(super) fn tile_pressure(outer: usize, drained: u64, pressure: &[f64], cfg: &TilePressureCfg) {
    let pressed: Vec<f64> = pressure.iter().copied().filter(|&p| p > 0.0).collect();
    log::info!(
        "    tile_pressure[outer={outer}]: drained_rejects={drained} nonzero_tiles={} max={:.3} mean_nz={:.3} weight={:.3} decay={:.3} step={:.3}",
        pressed.len(),
        pressed.iter().copied().fold(0.0, f64::max),
        mean(pressed.iter().sum(), pressed.len()),
        cfg.weight,
        cfg.decay,
        cfg.step,
    );
}

/// `Σ usage * cost` over the used pipes, split by where the cost comes from.
#[derive(Debug, Default)]
pub(super) struct EnergyDecomposition {
    base: f64,
    pub(super) static_cost: f64,
    /// BPR markup plus hardening history.
    congestion: f64,
    effective: f64,
    saturated_pipes: usize,
    max_util: f64,
    /// `R_eff / base` per pipe.
    markups: Vec<f64>,
}

impl EnergyDecomposition {
    pub(super) fn of(network: &PipeNetwork, model: &ResistanceModel) -> Self {
        let mut energy = Self::default();
        for (pipe_idx, pipe) in network.pipes.iter().enumerate() {
            let usage = pipe.net_count;
            if usage <= 0.0 {
                continue;
            }
            let congested = model.effective_resistance(pipe) + network.pipe_history[pipe_idx];
            let static_cost = network.pipe_static_cost(pipe_idx);
            energy.base += pipe.base_resistance * usage;
            energy.static_cost += static_cost * usage;
            energy.congestion += (congested - pipe.base_resistance) * usage;
            energy.effective += (congested + static_cost) * usage;
            if pipe.capacity > 0.0 {
                let util = usage / pipe.capacity;
                energy.max_util = energy.max_util.max(util);
                energy.saturated_pipes += usize::from(util > SATURATED_UTIL);
            }
            if pipe.base_resistance > 0.0 {
                energy.markups.push(congested / pipe.base_resistance);
            }
        }
        energy
    }

    pub(super) fn congestion_share(&self) -> f64 {
        if self.effective > 0.0 {
            self.congestion / self.effective
        } else {
            0.0
        }
    }

    /// Neither the Beckmann potential nor `base` includes the hardening term, so
    /// they stay comparable across congestion settings, unlike the share.
    pub(super) fn report(&self, network: &PipeNetwork, model: &ResistanceModel) {
        log::info!(
            "    E_decomp: base={:.1} static={:.1} cong={:.1} eff={:.1} cong_share={:.1}% sat_pipes={} max_util={:.2}  R_buckets: {}",
            self.base,
            self.static_cost,
            self.congestion,
            self.effective,
            self.congestion_share() * 100.0,
            self.saturated_pipes,
            self.max_util,
            histogram(
                &self.markups,
                &[("1-2x", 2.0), ("2-10x", 10.0), ("10-100x", 100.0), (">100x", f64::INFINITY)],
            ),
        );
        log::info!(
            "    E_potential: beckmann={:.1} history_total={:.1}",
            model.beckmann_potential(network),
            network.pipe_history.iter().sum::<f64>(),
        );
    }
}

/// Hops of a greedy longest-first walk over `distance` tiles with the UltraScale
/// span set.
fn greedy_span_hops(distance: i32) -> i32 {
    let (mut left, mut hops) = (distance, 0);
    for span in [12, 4, 2, 1] {
        hops += left / span;
        left %= span;
    }
    hops
}

/// Cost of a monotone walk that always takes the pipe with the lowest cost per
/// tile of progress. Against the label it shows what the search finds beyond
/// pricing. `None` when the walk gets stuck.
fn monotone_walk_cost(network: &PipeNetwork, source: usize, sink: usize) -> Option<f64> {
    let adj = &network.flat_adjacency;
    let target = network.node_xy(sink);
    let mut node = source;
    let mut total = 0.0f64;
    while node != sink {
        let tile = network.node_xy(node);
        let left = manhattan(tile, target);
        let steps = adj.range(node).filter_map(|e| {
            let next = network.node_xy(adj.neighbors[e] as usize);
            let is_monotone = (target.0 - next.0).abs() <= (target.0 - tile.0).abs()
                && (target.1 - next.1).abs() <= (target.1 - tile.1).abs();
            let progress = left - manhattan(next, target);
            let cost = f64::from(adj.cost_f[e]);
            (is_monotone && progress > 0).then(|| (cost / f64::from(progress), cost, e))
        });
        let (_, cost, edge) = steps.min_by(|a, b| a.0.total_cmp(&b.0))?;
        total += cost;
        node = adj.neighbors[edge] as usize;
    }
    Some(total)
}

/// A net's distance labels summed over its sinks, with closed-form references.
struct LabelledNet<'a> {
    info: &'a NetInfo,
    star: f64,
    hpwl: f64,
    manhattan: f64,
    span_hops: f64,
    walk: f64,
    stuck_walks: usize,
}

impl<'a> LabelledNet<'a> {
    /// `None` when a sink has no label.
    fn measure(
        info: &'a NetInfo,
        net_idx: usize,
        network: &PipeNetwork,
        dist_cache: &DistCache,
    ) -> Option<Self> {
        let driver = network.node_xy(info.driver_node());
        let mut net = Self {
            info,
            star: 0.0,
            hpwl: info.hpwl(network),
            manhattan: 0.0,
            span_hops: 0.0,
            walk: 0.0,
            stuck_walks: 0,
        };
        for sink in info.sinks() {
            let tile = network.node_xy(sink.node);
            let label = dist_cache.get(net_idx, sink.node, tile);
            if !label.is_finite() {
                return None;
            }
            net.star += label;
            net.manhattan += f64::from(manhattan(driver, tile));
            let (dx, dy) = ((tile.0 - driver.0).abs(), (tile.1 - driver.1).abs());
            net.span_hops += f64::from(greedy_span_hops(dx) + greedy_span_hops(dy));
            match monotone_walk_cost(network, info.driver_node(), sink.node) {
                Some(cost) => net.walk += cost,
                None => net.stuck_walks += 1,
            }
        }
        Some(net)
    }

    fn hpwl_over_star(&self) -> f64 {
        self.hpwl / self.star
    }
}

/// Compares the labels with HPWL, with Manhattan distance and with a monotone
/// walk. Must run after a solve and before a sweep moves the pins. `star/manh`
/// or `walk/star` of 1 means the search adds nothing over the closed form.
pub(super) fn labels_vs_hpwl(network: &PipeNetwork, net_infos: &[NetInfo], dist_cache: &DistCache) {
    let nets: Vec<LabelledNet<'_>> = net_infos
        .iter()
        .enumerate()
        .filter_map(|(idx, info)| LabelledNet::measure(info, idx, network, dist_cache))
        .collect();
    let total = |field: fn(&LabelledNet<'_>) -> f64| nets.iter().map(field).sum::<f64>();
    let count = |holds: fn(&LabelledNet<'_>) -> bool| nets.iter().filter(|net| holds(net)).count();
    let ratio = |a: f64, b: f64| if b > 0.0 { a / b } else { 0.0 };
    let (hpwl, star) = (total(|n| n.hpwl), total(|n| n.star));
    let (manhattan, walk) = (total(|n| n.manhattan), total(|n| n.walk));

    let mut comparable: Vec<&LabelledNet<'_>> = nets.iter().filter(|n| n.star > 0.5).collect();
    let ratio_above = |limit: f64| {
        let nets = comparable.iter();
        nets.filter(|n| n.hpwl_over_star() > limit).count()
    };
    let ratio_below = |limit: f64| {
        let nets = comparable.iter();
        nets.filter(|n| n.hpwl_over_star() < limit).count()
    };
    log::info!(
        "    HPWL_check (pre-sweep): n_valid={} sum_hpwl={hpwl:.0} sum_star={star:.0} global_ratio={:.3}  hpwl/star buckets: >5x={} >2x={} <0.5x={} <0.2x={}",
        nets.len(),
        ratio(hpwl, star),
        ratio_above(5.0),
        ratio_above(2.0),
        ratio_below(0.5),
        ratio_below(0.2),
    );
    log::info!(
        "    ClosedForm_check: sum_manh={manhattan:.0} star/manh={:.4} sum_hops={:.0} detour>5%={} detour>25%={}",
        ratio(star, manhattan),
        total(|n| n.span_hops),
        count(|n| n.manhattan > 0.5 && n.star / n.manhattan > 1.05),
        count(|n| n.manhattan > 0.5 && n.star / n.manhattan > 1.25),
    );
    log::info!(
        "    SearchValue_check: sum_straight={walk:.0} straight/star={:.4} search_wins>5%={} walk_fail={}",
        ratio(walk, star),
        count(|n| n.walk > n.star * 1.05),
        nets.iter().map(|n| n.stuck_walks).sum::<usize>(),
    );

    comparable.sort_by(|a, b| b.hpwl_over_star().total_cmp(&a.hpwl_over_star()));
    let log_nets = |title: &str, nets: &mut dyn Iterator<Item = &&LabelledNet<'_>>| {
        log::info!("    Top nets by {title}:");
        for net in nets.take(10) {
            log::info!(
                "      fanout={} hpwl={:.0} star={:.1} ratio={:.2}  name={}",
                net.info.sinks().len(),
                net.hpwl,
                net.star,
                net.hpwl_over_star(),
                net.info.name,
            );
        }
    };
    log_nets(
        "hpwl/star (HPWL overstates routing)",
        &mut comparable.iter(),
    );
    log_nets(
        "star/hpwl (HPWL understates routing)",
        &mut comparable.iter().rev(),
    );
}

/// Cells that sit on at least one net.
fn connected_cells<'a>(model: &NetCostModel<'a>) -> impl Iterator<Item = usize> + 'a {
    let cell_nets = model.cell_nets;
    (0..cell_nets.len()).filter(|&cell| !cell_nets[cell].is_empty())
}

/// Running count of tile mismatches and cost gaps against the fullscan optimum.
#[derive(Default)]
struct GapStats {
    cells: usize,
    tile_mismatches: usize,
    cost_mismatches: usize,
    sum: f64,
    max: f64,
}

impl GapStats {
    fn record(&mut self, same_tile: bool, gap: f64) {
        self.cells += 1;
        self.tile_mismatches += usize::from(!same_tile);
        self.cost_mismatches += usize::from(gap > COST_TOLERANCE);
        if gap.is_finite() {
            self.sum += gap;
            self.max = self.max.max(gap);
        }
    }

    fn report(&self, search: &str) {
        log::info!(
            "    {search} vs fullscan (iter 0, {} cells): cost_mismatch={} pos_mismatch={} avg_cost_gap={:.6} max_cost_gap={:.6}",
            self.cells,
            self.cost_mismatches,
            self.tile_mismatches,
            mean(self.sum, self.cells),
            self.max,
        );
    }
}

pub(super) fn bisection_vs_fullscan(model: &NetCostModel<'_>, positions: &Positions) {
    let header = "ci,cur_x,cur_y,cur_cost,fs_x,fs_y,fs_cost,bis_x,bis_y,bis_cost,\
                  d_bis_fs,d_cur_fs,d_cur_bis,cost_gap_bis_fs,cost_gap_cur_fs,\
                  n_nets,n_finite_positions,n_probes,n_probes_inf,n_improve_steps";
    let mut rows = vec![header.to_owned()];
    let mut gaps = GapStats::default();
    for cell in connected_cells(model) {
        let current = positions.tile(cell);
        let bisection = bisect_2d(model, cell, current);
        let bisected = bisection.best;
        let optimum = model.fullscan_argmin(cell);
        let cost = |tile: Tile| model.cost(cell, tile);
        let gap = |tile: Tile| (cost(tile) - cost(optimum)).max(0.0);
        gaps.record(bisected == optimum, gap(bisected));
        rows.push(format!(
            "{cell},{},{},{:.3},{},{},{:.3},{},{},{:.3},{},{},{},{:.3},{:.3},{},{},{},{},{}",
            current.0,
            current.1,
            cost(current),
            optimum.0,
            optimum.1,
            cost(optimum),
            bisected.0,
            bisected.1,
            cost(bisected),
            manhattan(bisected, optimum),
            manhattan(current, optimum),
            manhattan(current, bisected),
            gap(bisected),
            gap(current),
            model.cell_nets[cell].len(),
            model.plateau(cell, |_| true).scanned(),
            bisection.probes,
            bisection.infinite_probes,
            bisection.improvements,
        ));
    }
    gaps.report("Bisection");
    let path = &model.cfg.diagnostics.bisection_csv;
    write_lines(path, rows);
    log::info!("    wrote per-cell diag to {}", path.display());
}

/// Branch-and-bound must match the fullscan cost; tiles may differ on ties.
pub(super) fn branch_bound_vs_fullscan(
    model: &NetCostModel<'_>,
    pyramids: &[RegionMinPyramid],
    positions: &Positions,
) {
    let mut gaps = GapStats::default();
    for cell in connected_cells(model) {
        let found = branch_and_bound(model, pyramids, cell, positions.tile(cell));
        let optimum = model.fullscan_argmin(cell);
        let gap = (found.cost - model.cost(cell, optimum)).abs();
        gaps.record(found.tiles.contains(&optimum), gap);
    }
    gaps.report("BB");
}

/// Counts random cell pairs whose swap would lower the frozen-field cost. Many
/// means a coordinate-descent trap; few points at driver blindness or missing
/// cluster moves.
pub(super) fn swap_probe(model: &NetCostModel<'_>, positions: &Positions, outer: usize) {
    let OptTransPlacerCfg {
        seed, diagnostics, ..
    } = model.cfg;
    let n_cells = positions.len();
    if diagnostics.swap_probe_pairs == 0 || n_cells < 2 {
        return;
    }
    let mut rng_state = seed
        .wrapping_add(outer as u64)
        .wrapping_add(0x9E37_79B9_7F4A_7C15)
        .max(1);
    let mut random_cell = || {
        rng_state ^= rng_state << 13;
        rng_state ^= rng_state >> 7;
        rng_state ^= rng_state << 17;
        (rng_state as usize) % n_cells
    };
    let mut deltas: Vec<f64> = Vec::new();
    for _ in 0..diagnostics.swap_probe_pairs {
        let a = random_cell();
        let mut b = random_cell();
        while b == a {
            b = random_cell();
        }
        if model.cell_nets[a].is_empty() || model.cell_nets[b].is_empty() {
            continue;
        }
        let (tile_a, tile_b) = (positions.tile(a), positions.tile(b));
        let before = model.cost(a, tile_a) + model.cost(b, tile_b);
        let after = model.cost(a, tile_b) + model.cost(b, tile_a);
        if before.is_finite() && after.is_finite() {
            deltas.push(after - before);
        }
    }
    let improving: Vec<f64> = deltas
        .iter()
        .copied()
        .filter(|&delta| delta < -COST_TOLERANCE)
        .collect();
    log::info!(
        "    SwapProbe: tested={} improving={} ({:.1}%) avg_delta={:+.3} avg_improve={:.2} max_improve={:.2}",
        deltas.len(),
        improving.len(),
        100.0 * mean(improving.len() as f64, deltas.len()),
        mean(deltas.iter().sum(), deltas.len()),
        0.0 - mean(improving.iter().sum(), improving.len()),
        0.0 - improving.iter().copied().fold(0.0, f64::min),
    );
}
