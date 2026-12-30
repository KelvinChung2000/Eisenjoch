use std::time::Instant;

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::context::Context;
use crate::netlist::CellId;
use crate::placer::init;
use crate::placer::pipeline::PlacerPipeline;
use crate::placer::PlacerError;

use super::config::{AnnealCfg, CriticalityEstimate, LandUseCfg};
use super::control_sets::{ControlSets, SliceGroups};
use super::failed;
use super::interaction::{self, Interaction};
use super::sinkhorn::{sinkhorn, Duals, SinkhornOutcome, Support};
use super::timing::Timing;
use super::transform::l1_transform;
use super::zones::{Demand, Resource, Resources, TileCapacity, ZoneLevel};

const HARD_ROW: f64 = 0.9;
const PROLONG_FLOOR: f64 = 1e-3;
const PRUNE_BELOW: f64 = 1e-6;

pub(super) struct Assignment {
    pub level: ZoneLevel,
    pub support: Support,
    pub p: Vec<f64>,
}

impl Assignment {
    /// The entry of row `i` with the most mass.
    pub(super) fn best_entry(&self, i: usize) -> usize {
        let best = self
            .support
            .row(i)
            .max_by(|&a, &b| self.p[a].total_cmp(&self.p[b]));
        best.expect("every row has a zone")
    }

    /// Centroid of an entry's zone.
    fn centroid(&self, entry: usize) -> (f64, f64) {
        self.level.centre(self.support.zone[entry])
    }

    pub(super) fn mean_positions(&self) -> Vec<[f64; 2]> {
        (0..self.support.rows())
            .map(|i| {
                self.support.row(i).fold([0.0; 2], |[x, y], e| {
                    let (zone_x, zone_y) = self.centroid(e);
                    [x + self.p[e] * zone_x, y + self.p[e] * zone_y]
                })
            })
            .collect()
    }
}

fn splitmix(mut x: u64) -> f64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    ((x ^ (x >> 31)) >> 11) as f64 / (1u64 << 53) as f64
}

pub(super) fn cluster_children(ctx: &Context, root: CellId) -> Vec<CellId> {
    ctx.design
        .clusters
        .get(&root)
        .map_or_default(|cluster| cluster.constr_children.clone())
}

fn row_demands(
    ctx: &Context,
    rows: &[CellId],
    resources: &mut Resources,
) -> Result<Vec<Demand>, PlacerError> {
    let registers = ctx.device().site_registers();
    rows.iter()
        .map(|&c| {
            let mut demand = Demand::default();
            let children = cluster_children(ctx, c);
            let bucket = ctx.resolve_bucket(ctx.design.cell(c).cell_type);
            let register = registers
                .iter()
                .find(|register| register.bel_type == bucket);
            if let Some(register) = register.filter(|_| children.is_empty()) {
                let r = resources.index_of(Resource::data_input(register))?;
                demand
                    .add(r)
                    .map_err(|e| failed(format!("land_use data input: {e}")))?;
            }
            for member in std::iter::once(c).chain(children) {
                let r = resources.index_of(Resource::Bucket(
                    ctx.resolve_bucket(ctx.design.cell(member).cell_type),
                ))?;
                demand.add(r).map_err(|e| {
                    failed(format!(
                        "land_use: {} in cluster {}",
                        e,
                        ctx.name_of(ctx.design.cell(c).name)
                    ))
                })?;
            }
            Ok(demand)
        })
        .collect()
}

fn zone_sizes(cfg: &LandUseCfg) -> Result<Vec<(usize, usize)>, PlacerError> {
    let finest = (cfg.finest_zone, cfg.finest_zone);
    let (mut w, mut h) = (cfg.zone_w, cfg.zone_h);
    let mut sizes = vec![(w, h)];
    while (w, h) != finest {
        if w < finest.0 || h < finest.1 {
            return Err(failed(format!(
                "land_use zone halving from {}x{} never reaches the finest {}x{}",
                cfg.zone_w, cfg.zone_h, finest.0, finest.1
            )));
        }
        let next = (w.div_ceil(2), h.div_ceil(2));
        if w % next.0 != 0 || h % next.1 != 0 {
            return Err(failed(format!(
                "land_use zone {w}x{h} does not split evenly into {next:?}"
            )));
        }
        sizes.push(next);
        (w, h) = next;
    }
    Ok(sizes)
}

fn initial_assignment(
    level: ZoneLevel,
    demand: &[Demand],
    seed: u64,
    noise: f64,
) -> Result<Assignment, PlacerError> {
    let zones = level.zones() as u32;
    let rows: Vec<Vec<u32>> = demand
        .iter()
        .map(|&d| (0..zones).filter(|&z| level.hosts(z, d)).collect())
        .collect();
    let support = Support::new(&rows, demand.to_vec(), level.zones())?;
    let mut p = vec![0.0; support.entries()];
    for (i, &d) in demand.iter().enumerate() {
        let range = support.row(i);
        let mut total = 0.0;
        for e in range.clone() {
            let jitter = 1.0 + noise * (2.0 * splitmix(seed ^ ((i as u64) << 32) ^ e as u64) - 1.0);
            p[e] = level.demand_capacity(support.zone[e], d) * jitter;
            total += p[e];
        }
        range.for_each(|e| p[e] /= total);
    }
    Ok(Assignment { level, support, p })
}

/// Children of each row's occupied coarse zones and of those within `radius` of its argmax, seeded by parent mass.
fn refine(coarse: &Assignment, level: ZoneLevel, radius: usize) -> Result<Assignment, PlacerError> {
    let fx = coarse.level.zw / level.zw;
    let fy = coarse.level.zh / level.zh;
    let rows: Vec<(Vec<u32>, Vec<f64>)> = (0..coarse.support.rows())
        .into_par_iter()
        .map(|i| {
            let range = coarse.support.row(i);
            let d = coarse.support.demand[i];
            let (bx, by) = coarse
                .level
                .coords(coarse.support.zone[coarse.best_entry(i)]);
            let mut parents: Vec<u32> = range
                .clone()
                .filter(|&e| coarse.p[e] >= PROLONG_FLOOR)
                .map(|e| coarse.support.zone[e])
                .collect();
            for py in by.saturating_sub(radius)..=(by + radius).min(coarse.level.ny - 1) {
                for px in bx.saturating_sub(radius)..=(bx + radius).min(coarse.level.nx - 1) {
                    parents.push(coarse.level.zone(px, py));
                }
            }
            parents.sort_unstable();
            parents.dedup();
            let mut zones = Vec::new();
            let mut mass = Vec::new();
            for parent in parents {
                let (px, py) = coarse.level.coords(parent);
                let parent_p = coarse.support.zone[range.clone()]
                    .binary_search(&parent)
                    .map_or(0.0, |k| coarse.p[range.start + k]);
                for cy in py * fy..((py + 1) * fy).min(level.ny) {
                    for cx in px * fx..((px + 1) * fx).min(level.nx) {
                        let z = level.zone(cx, cy);
                        if level.hosts(z, d) {
                            zones.push(z);
                            mass.push((parent_p + PROLONG_FLOOR) * level.demand_capacity(z, d));
                        }
                    }
                }
            }
            let mut order: Vec<usize> = (0..zones.len()).collect();
            order.sort_unstable_by_key(|&k| zones[k]);
            let total: f64 = mass.iter().sum();
            (
                order.iter().map(|&k| zones[k]).collect(),
                order.iter().map(|&k| mass[k] / total).collect(),
            )
        })
        .collect();
    let (zones, masses): (Vec<Vec<u32>>, Vec<Vec<f64>>) = rows.into_iter().unzip();
    let support = Support::weighted(
        &zones,
        coarse.support.demand.clone(),
        coarse.support.mass.clone(),
        level.zones(),
    )?;
    let p = masses.into_iter().flatten().collect();
    Ok(Assignment { level, support, p })
}

/// Writes `G = A P D + fixed`, per cell of each row, into `g` and returns `0.5 <P, A P D> + <P, fixed>`.
fn gradient(asg: &Assignment, inter: &Interaction, cost_x: f64, cost_y: f64, g: &mut [f64]) -> f64 {
    let (nx, ny) = (asg.level.nx, asg.level.ny);
    let rows = asg.support.rows();
    let mut mx = vec![0.0; rows * nx];
    let mut my = vec![0.0; rows * ny];
    mx.par_chunks_mut(nx)
        .zip(my.par_chunks_mut(ny))
        .enumerate()
        .for_each(|(j, (mxj, myj))| {
            for e in asg.support.row(j) {
                let (zx, zy) = asg.level.coords(asg.support.zone[e]);
                mxj[zx] += asg.p[e];
                myj[zy] += asg.p[e];
            }
        });
    let per_row: Vec<(Vec<f64>, f64)> = (0..rows)
        .into_par_iter()
        .map(|i| {
            let mut pull_x = vec![0.0; nx];
            let mut pull_y = vec![0.0; ny];
            let mut fix_x = vec![0.0; nx];
            let mut fix_y = vec![0.0; ny];
            let neighbours = inter.a.as_ref().row_idx_of_col_raw(i);
            let weights = inter.a.as_ref().val_of_col(i);
            for (&j, &w) in neighbours.iter().zip(weights) {
                for (acc, m) in pull_x.iter_mut().zip(&mx[j * nx..(j + 1) * nx]) {
                    *acc += w * m;
                }
                for (acc, m) in pull_y.iter_mut().zip(&my[j * ny..(j + 1) * ny]) {
                    *acc += w * m;
                }
            }
            for pull in &inter.fixed[i] {
                let (zx, zy) = asg.level.zone_of_tile(pull.x, pull.y);
                fix_x[zx] += pull.weight;
                fix_y[zy] += pull.weight;
            }
            let mut t = [vec![0.0; nx], vec![0.0; ny], vec![0.0; nx], vec![0.0; ny]];
            l1_transform(&asg.level.col_x, &pull_x, &mut t[0]);
            l1_transform(&asg.level.row_y, &pull_y, &mut t[1]);
            l1_transform(&asg.level.col_x, &fix_x, &mut t[2]);
            l1_transform(&asg.level.row_y, &fix_y, &mut t[3]);
            let mut energy = 0.0;
            let gi = asg
                .support
                .row(i)
                .map(|e| {
                    let (zx, zy) = asg.level.coords(asg.support.zone[e]);
                    let pair = cost_x * t[0][zx] + cost_y * t[1][zy];
                    let fixed = cost_x * t[2][zx] + cost_y * t[3][zy];
                    energy += asg.p[e] * (0.5 * pair + fixed);
                    (pair + fixed) / asg.support.mass[i]
                })
                .collect();
            (gi, energy)
        })
        .collect();
    let mut energy = 0.0;
    for (i, (gi, ei)) in per_row.into_iter().enumerate() {
        g[asg.support.row(i)].copy_from_slice(&gi);
        energy += ei;
    }
    energy
}

/// Median over the cells of the gradient range that each cell's row sees.
fn median_spread(asg: &Assignment, g: &[f64]) -> Result<f64, PlacerError> {
    let mut spreads: Vec<(f64, f64)> = (0..asg.support.rows())
        .filter(|&i| asg.support.row(i).len() > 1)
        .map(|i| {
            let row = &g[asg.support.row(i)];
            let spread = row.iter().copied().fold(f64::NEG_INFINITY, f64::max)
                - row.iter().copied().fold(f64::INFINITY, f64::min);
            (spread, asg.support.mass[i])
        })
        .collect();
    if spreads.is_empty() {
        return Ok(1.0);
    }
    spreads.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
    let half = (spreads.iter().map(|&(_, cells)| cells).sum::<f64>() / 2.0).floor();
    let mut below = 0.0;
    let &(median, _) = spreads
        .iter()
        .find(|(_, cells)| {
            below += cells;
            below > half
        })
        .expect("every row holds at least one cell");
    if median <= 0.0 {
        return Err(failed(
            "land_use gradient has zero spread on the median row",
        ));
    }
    Ok(median)
}

fn hardness(asg: &Assignment) -> (f64, f64) {
    let rows = asg.support.rows();
    let (hard, entropy) = (0..rows)
        .into_par_iter()
        .map(|i| {
            let row = &asg.p[asg.support.row(i)];
            let peak = row.iter().copied().fold(0.0, f64::max);
            let h: f64 = row.iter().filter(|&&q| q > 0.0).map(|&q| -q * q.ln()).sum();
            let cells = asg.support.mass[i];
            (if peak > HARD_ROW { cells } else { 0.0 }, cells * h)
        })
        .reduce(|| (0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
    let cells: f64 = asg.support.mass.iter().sum();
    (hard / cells, entropy / cells)
}

/// Drop entries below `PRUNE_BELOW`, keeping each row's largest, so the support shrinks as `P` hardens.
fn prune(asg: &mut Assignment) -> Result<(), PlacerError> {
    let kept: Vec<(Vec<u32>, Vec<f64>)> = (0..asg.support.rows())
        .into_par_iter()
        .map(|i| {
            let best = asg.best_entry(i);
            asg.support
                .row(i)
                .filter(|&e| e == best || asg.p[e] >= PRUNE_BELOW)
                .map(|e| (asg.support.zone[e], asg.p[e]))
                .unzip()
        })
        .collect();
    let (zones, masses): (Vec<Vec<u32>>, Vec<Vec<f64>>) = kept.into_iter().unzip();
    asg.support = Support::weighted(
        &zones,
        std::mem::take(&mut asg.support.demand),
        std::mem::take(&mut asg.support.mass),
        asg.level.zones(),
    )?;
    asg.p = masses.into_iter().flatten().collect();
    Ok(())
}

fn mean_position(asg: &Assignment) -> (f64, f64) {
    let (sx, sy) = (0..asg.support.entries())
        .into_par_iter()
        .map(|e| {
            let (x, y) = asg.centroid(e);
            (asg.p[e] * x, asg.p[e] * y)
        })
        .reduce(|| (0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
    let rows = asg.support.rows() as f64;
    (sx / rows, sy / rows)
}

/// Log of the softassign kernel `P^(1-step) * exp(-step * beta * G)`, where `G` includes
/// the self-amplification term.
fn softassign_logits(g: &[f64], p: &[f64], beta: f64, spread: f64, cfg: &AnnealCfg) -> Vec<f64> {
    let amplify = cfg.self_amplification * spread;
    let memory = 1.0 - cfg.step;
    g.par_iter()
        .zip(p)
        .map(|(&ge, &pe)| {
            let fresh = -cfg.step * beta * (ge - amplify * pe);
            if memory == 0.0 {
                fresh
            } else {
                fresh + memory * pe.max(f64::MIN_POSITIVE).ln()
            }
        })
        .collect()
}

/// Sums `term(0..entries)` in chunks of fixed size, so the thread count cannot change the rounding.
fn ordered_sum(entries: usize, term: impl Fn(usize) -> f64 + Sync) -> f64 {
    const CHUNK: usize = 8192;
    let partial: Vec<f64> = (0..entries.div_ceil(CHUNK))
        .into_par_iter()
        .map(|c| (c * CHUNK..((c + 1) * CHUNK).min(entries)).map(&term).sum())
        .collect();
    partial.iter().sum()
}

/// The free energy `<P, A P D>/2 + <P, F> + <P, ln P>/beta` along `from + share * (to - from)`.
/// `slope` and `curvature` describe its quadratic part.
struct Chord<'a> {
    support: &'a Support,
    from: &'a [f64],
    to: &'a [f64],
    slope: f64,
    curvature: f64,
    beta: f64,
}

impl Chord<'_> {
    fn derivative(&self, share: f64) -> f64 {
        let mixing = ordered_sum(self.from.len(), |e| {
            let d = self.to[e] - self.from[e];
            if d == 0.0 {
                0.0
            } else {
                let log_p = (self.from[e] + share * d).max(f64::MIN_POSITIVE).ln();
                self.support.entry_mass(e) * d * log_p
            }
        });
        self.slope + share * self.curvature + mixing / self.beta
    }

    /// Exact line search of Evans' partial linearisation (Transportation Research 10, 1976).
    fn minimiser(&self, tolerance: f64) -> f64 {
        if self.derivative(1.0) <= 0.0 {
            return 1.0;
        }
        let (mut low, mut high) = (0.0, 1.0);
        while high - low > tolerance {
            let mid = f64::midpoint(low, high);
            if self.derivative(mid) <= 0.0 {
                low = mid;
            } else {
                high = mid;
            }
        }
        f64::midpoint(low, high)
    }
}

/// The gradient `g` of an assignment and its energy without the entropy term.
struct Linearisation {
    g: Vec<f64>,
    energy: f64,
}

impl Linearisation {
    fn at(asg: &Assignment, inter: &Interaction, cfg: &LandUseCfg) -> Self {
        let mut g = vec![0.0; asg.support.entries()];
        let energy = gradient(asg, inter, cfg.cost_x, cfg.cost_y, &mut g);
        Self { g, energy }
    }
}

/// Moves `asg` back along the chord from `from` to the least free energy.
/// Returns the share of the step kept and the linearisation there, which is exact as `G` is affine in `P`.
fn line_search(
    asg: &mut Assignment,
    from: &[f64],
    here: &Linearisation,
    inter: &Interaction,
    cfg: &LandUseCfg,
    beta: f64,
) -> (f64, Linearisation) {
    let there = Linearisation::at(asg, inter, cfg);
    let step = |e: usize| asg.support.entry_mass(e) * (asg.p[e] - from[e]);
    let chord = Chord {
        support: &asg.support,
        from,
        to: &asg.p,
        slope: ordered_sum(from.len(), |e| here.g[e] * step(e)),
        curvature: ordered_sum(from.len(), |e| (there.g[e] - here.g[e]) * step(e)),
        beta,
    };
    let share = chord.minimiser(cfg.anneal.inner_tolerance);
    let energy = here.energy + share * chord.slope + 0.5 * share * share * chord.curvature;
    let blend = |a: &[f64], b: &[f64]| -> Vec<f64> {
        a.par_iter()
            .zip(b)
            .map(|(&a, &b)| a + share * (b - a))
            .collect()
    };
    let g = blend(&here.g, &there.g);
    asg.p = blend(from, &asg.p);
    (share, Linearisation { g, energy })
}

/// Mean L1 distance per cell from assignment `from` to assignment `to`.
fn mean_change(support: &Support, from: &[f64], to: &[f64]) -> f64 {
    ordered_sum(to.len(), |e| {
        support.entry_mass(e) * (to[e] - from[e]).abs()
    }) / support.mass.iter().sum::<f64>()
}

fn anneal(
    asg: &mut Assignment,
    inter: &Interaction,
    cfg: &LandUseCfg,
    groups: Option<&SliceGroups>,
    depth: usize,
) -> Result<(), PlacerError> {
    let k = asg.level.k;
    let entries = asg.support.entries();
    let mut duals = Duals::zero(asg.support.rows(), asg.level.zones(), k);
    duals.slices = groups.map(|g| g.free_slices(&asg.level));
    let mut scale = None;
    let mut gamma = cfg.anneal.gamma_start;
    let mut updates = 0;
    let mut steps = 0;
    let started = Instant::now();
    let mut total_sweeps = 0usize;
    let searches = cfg
        .anneal
        .line_search_from
        .is_some_and(|first| depth >= first);
    let mut shares: Vec<f64> = Vec::new();
    'schedule: loop {
        steps += 1;
        let mut energy = 0.0;
        let mut sweeps = 0;
        let mut overload = 0.0;
        let mut change = f64::INFINITY;
        let mut share = 1.0;
        let mut searched: Option<Linearisation> = None;
        let mut inner = 0;
        while inner < cfg.anneal.inner_max
            && change > cfg.anneal.inner_tolerance
            && share > cfg.anneal.inner_tolerance
        {
            let here = searched
                .take()
                .unwrap_or_else(|| Linearisation::at(asg, inter, cfg));
            energy = here.energy;
            let spread = match scale {
                Some(s) => s,
                None => *scale.insert(median_spread(asg, &here.g)?),
            };
            let beta = gamma / spread;
            let logits = softassign_logits(&here.g, &asg.p, beta, spread, &cfg.anneal);
            let mut next = vec![0.0; asg.support.entries()];
            if let (Some(slices), Some(groups)) = (duals.slices.as_mut(), groups) {
                slices.weight = groups.weights(asg);
                slices.floor = groups.price_floor(gamma);
            }
            let outcome = sinkhorn(
                &asg.support,
                &logits,
                &asg.level.cap,
                k,
                &mut duals,
                &cfg.sinkhorn,
                &mut next,
            );
            match outcome {
                SinkhornOutcome::Converged {
                    sweeps: s,
                    overload: o,
                } => (sweeps, overload) = (s, o),
                SinkhornOutcome::Exhausted { overload: o } if updates > 0 => {
                    log::info!(
                        "[land_use] L{depth} stops at gamma={gamma:.3}: Sinkhorn overload {o:.4} after {} sweeps",
                        cfg.sinkhorn.max_sweeps
                    );
                    break 'schedule;
                }
                SinkhornOutcome::Exhausted { overload: o } => {
                    return Err(failed(format!(
                    "land_use L{depth}: Sinkhorn overload {o:.4} after {} sweeps at the first step",
                    cfg.sinkhorn.max_sweeps
                )))
                }
            }
            change = mean_change(&asg.support, &asg.p, &next);
            if !change.is_finite() {
                return Err(failed(format!(
                    "land_use L{depth}: the assignment is not finite at gamma={gamma:.3}. Lower `gamma_max` or the slice price cap."
                )));
            }
            total_sweeps += sweeps;
            let from = std::mem::replace(&mut asg.p, next);
            if searches {
                let (kept, at_kept) = line_search(asg, &from, &here, inter, cfg, beta);
                share = kept;
                shares.push(kept);
                searched = Some(at_kept);
            }
            let (mean_x, mean_y) = mean_position(asg);
            log::info!(
                "[land_use]   L{depth} update={updates} gamma={gamma:.3} sweeps={sweeps} E={energy:.1} dP={change:.4} mean=({mean_x:.1},{mean_y:.1})"
            );
            updates += 1;
            inner += 1;
        }
        let (hard, entropy) = hardness(asg);
        log::info!(
            "[land_use] L{depth} {}x{} step={steps} gamma={gamma:.3} inner={inner} dP={change:.4} E={energy:.1} sweeps={sweeps} overload={overload:.4} hard={hard:.3} H={entropy:.3} entries={}",
            asg.level.zw, asg.level.zh, asg.support.entries()
        );
        prune(asg)?;
        if hard >= cfg.anneal.hard_fraction || gamma >= cfg.anneal.gamma_max {
            break;
        }
        gamma *= cfg.anneal.gamma_growth;
        duals.scale(cfg.anneal.gamma_growth);
    }
    log::info!(
        "[land_use] L{depth} done: {steps} beta steps, {updates} updates, {total_sweeps} sweeps, {} zones, {} entries at start, {:.2}s",
        asg.level.zones(),
        entries,
        started.elapsed().as_secs_f64()
    );
    if !shares.is_empty() {
        log::info!(
            "[land_use] L{depth} line search: mean share {:.3}, least {:.3} over {} updates",
            shares.iter().sum::<f64>() / shares.len() as f64,
            shares.iter().copied().fold(f64::INFINITY, f64::min),
            shares.len()
        );
    }
    Ok(())
}

fn row_of(ctx: &Context, cell_row: &FxHashMap<CellId, u32>, c: CellId) -> Option<u32> {
    let cell = ctx.design.cell(c);
    cell_row
        .get(&c)
        .or_else(|| cell.cluster.and_then(|r| cell_row.get(&r)))
        .copied()
}

/// A row's target, or a bound cell's tile; cluster children sit at their root.
fn cell_xy(
    ctx: &Context,
    cell_row: &FxHashMap<CellId, u32>,
    (x, y): (&[f64], &[f64]),
    c: CellId,
) -> Option<(f64, f64)> {
    match row_of(ctx, cell_row, c) {
        Some(i) => Some((x[i as usize], y[i as usize])),
        None => ctx
            .cell_loc(c)
            .map(|loc| (f64::from(loc.x), f64::from(loc.y))),
    }
}

/// Centroid of each row's most likely zone.
fn argmax_targets(asg: &Assignment) -> (Vec<f64>, Vec<f64>) {
    (0..asg.support.rows())
        .map(|i| asg.centroid(asg.best_entry(i)))
        .unzip()
}

/// Times the design again with every row at its most likely zone.
fn retime(
    timing: &mut Timing,
    ctx: &Context,
    cell_row: &FxHashMap<CellId, u32>,
    asg: &Assignment,
) -> Result<(), PlacerError> {
    let (x, y) = argmax_targets(asg);
    timing.refresh(
        |a, b| row_of(ctx, cell_row, a) == row_of(ctx, cell_row, b),
        |c| {
            cell_xy(ctx, cell_row, (&x, &y), c).ok_or_else(|| {
                failed(format!(
                    "land_use timing: cell {} is neither movable nor bound",
                    ctx.name_of(ctx.design.cell(c).name)
                ))
            })
        },
    )
}

/// Centroids of the zones that keep every original row within the BEL and slice capacities.
fn rounded_targets(
    groups: &SliceGroups,
    asg: &Assignment,
    cfg: &LandUseCfg,
) -> Result<(Vec<f64>, Vec<f64>), PlacerError> {
    let zones = groups.round(asg, (cfg.cost_x, cfg.cost_y))?;
    Ok(zones.into_iter().map(|z| asg.level.centre(z)).unzip())
}

/// Fails for zone-placed criticalities, because the timing refresh cannot follow the contracted rows.
fn group_into_slices(
    sets: ControlSets,
    asg: Assignment,
    inter: &Interaction,
    cfg: &LandUseCfg,
) -> Result<(Assignment, Interaction, SliceGroups), PlacerError> {
    if cfg
        .timing
        .is_some_and(|term| term.estimate == CriticalityEstimate::ZonePlaced)
    {
        return Err(failed(
            "land_use cannot re-time grouped flip-flops. Use the ideal timing criticality, or unset `slice_grouping`.",
        ));
    }
    sets.contract(asg, inter)
}

/// HPWL (dx + dy) of the targets before legalisation.
fn target_hpwl(ctx: &Context, cell_row: &FxHashMap<CellId, u32>, x: &[f64], y: &[f64]) -> f64 {
    let at = |c: CellId| cell_xy(ctx, cell_row, (x, y), c);
    ctx.design
        .iter_alive_nets()
        .filter_map(|(_, net)| {
            let driver = net.driver()?;
            let points: Vec<(f64, f64)> = std::iter::once(driver.cell)
                .chain(
                    net.users()
                        .iter()
                        .filter(|u| u.is_connected())
                        .map(|u| u.cell),
                )
                .filter_map(at)
                .collect();
            (points.len() > 1).then(|| {
                let span = |f: fn(&(f64, f64)) -> f64| {
                    points.iter().map(f).fold(f64::NEG_INFINITY, f64::max)
                        - points.iter().map(f).fold(f64::INFINITY, f64::min)
                };
                span(|p| p.0) + span(|p| p.1)
            })
        })
        .sum()
}

/// Legalises the targets. `EISENJOCH_LU_LUT6` then moves the lone LUTs to the wide half of their slot.
fn legalise(
    ctx: &mut Context,
    rows: &[CellId],
    (x, y): (&[f64], &[f64]),
    cfg: &LandUseCfg,
) -> Result<(), PlacerError> {
    crate::placer::legalize::legalize(ctx, rows, x, y, cfg.legalization)?;
    if crate::env::flag("EISENJOCH_LU_LUT6") {
        let stats = crate::placer::lone_luts::move_lone_luts(ctx);
        log::info!("[land_use] {stats:?}");
    }
    Ok(())
}

pub fn place_land_use(ctx: &mut Context, cfg: &LandUseCfg) -> Result<(), PlacerError> {
    let mut cfg = cfg.clone();
    cfg.apply_env_overrides();
    let cfg = &cfg;
    log::info!("[land_use] {cfg:?}");
    let started = Instant::now();
    ctx.reseed_rng(cfg.seed);
    let (_, rows) = init::collect_movable_cells(ctx);
    if rows.is_empty() {
        return PlacerPipeline::validate(ctx);
    }
    if let Some(&c) = rows.iter().find(|&&c| ctx.design.cell(c).region.is_some()) {
        return Err(failed(format!(
            "land_use does not model region constraints, but {} has one",
            ctx.name_of(ctx.design.cell(c).name)
        )));
    }
    let cell_row: FxHashMap<CellId, u32> = rows
        .iter()
        .enumerate()
        .map(|(i, &c)| (c, i as u32))
        .collect();
    let mut resources = Resources { items: Vec::new() };
    let demand = row_demands(ctx, &rows, &mut resources)?;
    let sets = cfg
        .slice_grouping
        .map(|grouping| ControlSets::build(ctx, &rows, &mut resources, grouping))
        .transpose()?;
    let tiles = TileCapacity::build(ctx, &resources, cfg.lut_sites);
    let sizes = zone_sizes(cfg)?;
    let mut timing = cfg
        .timing
        .map(|term| Timing::ideal(ctx, term))
        .transpose()?;
    let weights = timing
        .as_ref()
        .map(|t| t.weights(ctx, &sizes, 0))
        .transpose()?;
    let mut inter = interaction::build(
        ctx,
        &cell_row,
        rows.len(),
        cfg.clique_max_pins,
        weights.as_ref(),
    )?;
    log::info!(
        "[land_use] {} rows, resources {:?}, nnz(A)={}, {:?}, setup {:.2}s",
        rows.len(),
        resources
            .items
            .iter()
            .map(|&resource| resource.describe(ctx))
            .collect::<Vec<_>>(),
        inter.a.compute_nnz(),
        inter.stats,
        started.elapsed().as_secs_f64()
    );
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(cfg.num_threads.max(1))
        .build()
        .map_err(|e| failed(format!("land_use thread pool: {e}")))?;
    let (asg, groups) = pool.install(|| -> Result<_, PlacerError> {
        let mut asg = initial_assignment(
            ZoneLevel::build(&tiles, sizes[0].0, sizes[0].1),
            &demand,
            cfg.seed,
            cfg.init_noise,
        )?;
        anneal(&mut asg, &inter, cfg, None, 0)?;
        let mut groups = None;
        if let Some(sets) = sets.filter(|s| s.short_of_slices(&asg, cfg.sinkhorn.tolerance)) {
            let (grouped, grouped_inter, slices) = group_into_slices(sets, asg, &inter, cfg)?;
            (asg, inter) = (grouped, grouped_inter);
            anneal(&mut asg, &inter, cfg, Some(&slices), 0)?;
            groups = Some(slices);
        }
        for (depth, &(zw, zh)) in sizes.iter().enumerate().skip(1) {
            if let Some(t) = timing.as_mut().filter(|t| t.changes_with_level()) {
                let tt = Instant::now();
                if t.term.estimate == CriticalityEstimate::ZonePlaced {
                    retime(t, ctx, &cell_row, &asg)?;
                }
                let weights = t.weights(ctx, &sizes, depth)?;
                inter = interaction::build(
                    ctx,
                    &cell_row,
                    rows.len(),
                    cfg.clique_max_pins,
                    Some(&weights),
                )?;
                if let Some(groups) = &groups {
                    inter = groups.merge(&inter)?;
                }
                log::info!(
                    "[land_use] L{depth} timing refresh {:.2}s",
                    tt.elapsed().as_secs_f64()
                );
            }
            asg = refine(&asg, ZoneLevel::build(&tiles, zw, zh), cfg.support_radius)?;
            anneal(&mut asg, &inter, cfg, groups.as_ref(), depth)?;
        }
        Ok((asg, groups))
    })?;
    let (target_x, target_y) = match &groups {
        Some(groups) => rounded_targets(groups, &asg, cfg)?,
        None => argmax_targets(&asg),
    };
    log::info!(
        "[land_use] global {:.2}s, target HPWL {:.0}",
        started.elapsed().as_secs_f64(),
        target_hpwl(ctx, &cell_row, &target_x, &target_y)
    );
    legalise(ctx, &rows, (&target_x, &target_y), cfg)?;
    log::info!(
        "[land_use] legalised {:.2}s",
        started.elapsed().as_secs_f64()
    );
    PlacerPipeline::validate(ctx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn uniform_level(side: usize, zone: usize) -> ZoneLevel {
        let tiles = TileCapacity {
            width: side,
            height: side,
            k: 1,
            cap: vec![1.0; side * side],
        };
        ZoneLevel::build(&tiles, zone, zone)
    }

    #[rstest]
    #[case::occupied_far_from_the_argmax(0.4, true)]
    #[case::below_the_prolongation_floor(1e-4, false)]
    fn refinement_keeps_the_occupied_parents(#[case] far_mass: f64, #[case] kept: bool) {
        let mut demand = Demand::default();
        demand.add(0).unwrap();
        let coarse = Assignment {
            level: uniform_level(16, 4),
            support: Support::new(&[vec![0, 15]], vec![demand], 16).unwrap(),
            p: vec![1.0 - far_mass, far_mass],
        };
        let fine = refine(&coarse, uniform_level(16, 2), 1).unwrap();
        let far_corner = fine.level.zone(7, 7);
        assert_eq!(fine.support.zone.contains(&far_corner), kept);
        assert!((fine.p.iter().sum::<f64>() - 1.0).abs() < 1e-12);
    }

    #[rstest]
    #[case::one_thread(1)]
    #[case::three_threads(3)]
    #[case::five_threads(5)]
    fn mean_change_does_not_depend_on_the_thread_count(#[case] threads: usize) {
        let (rows, zones) = (12_501, 8);
        let entries = rows * zones;
        let mass = (0..rows).map(|i| (i % 4 + 1) as f64).collect();
        let every_zone: Vec<u32> = (0..zones as u32).collect();
        let demand = vec![Demand::default(); rows];
        let support = Support::weighted(&vec![every_zone; rows], demand, mass, zones).unwrap();
        let from: Vec<f64> = (0..entries).map(|e| splitmix(e as u64)).collect();
        let to: Vec<f64> = (0..entries)
            .map(|e| splitmix((e + entries) as u64))
            .collect();
        let on = |threads: usize| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .unwrap()
                .install(|| mean_change(&support, &from, &to))
        };
        assert_eq!(on(threads).to_bits(), on(8).to_bits());
    }

    #[rstest]
    #[case::downhill_all_the_way(-3.0, 2.0, 1.0)]
    #[case::least_energy_inside(-1.0, 4.0, 0.25)]
    fn line_search_stops_at_the_least_free_energy(
        #[case] slope: f64,
        #[case] curvature: f64,
        #[case] share: f64,
    ) {
        let support = Support::new(&[vec![0, 1]], vec![Demand::default()], 2).unwrap();
        let chord = Chord {
            support: &support,
            from: &[0.7, 0.3],
            to: &[0.3, 0.7],
            slope,
            curvature,
            beta: f64::INFINITY,
        };
        assert!((chord.minimiser(1e-6) - share).abs() < 1e-6);
    }
}
