use std::collections::BTreeMap;
use std::time::Instant;

use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::context::{Context, XILINX_UARCH};
use crate::netlist::CellId;
use crate::placer::init;
use crate::placer::pipeline::PlacerPipeline;
use crate::placer::{PlacerError, PriceMap, SitePrices, SiteResource};

use super::config::{AnnealCfg, CriticalityEstimate, LandUseCfg};
use super::control_sets::{ControlSets, SliceGroups};
use super::failed;
use super::interaction::{self, Interaction};
use super::sinkhorn::{sinkhorn, Duals, SinkhornOutcome, Support, ZoneLimits};
use super::timing::Timing;
use super::transform::{l1_transform, l1_transform_at};
use super::zones::{Footprint, Resources, RowDemand, TileCapacity, ZoneLevel, ZoneLoads};

const HARD_ROW: f64 = 0.9;
const PROLONG_FLOOR: f64 = 1e-3;
const PRUNE_BELOW: f64 = 1e-6;

pub(super) struct Assignment {
    pub level: ZoneLevel,
    pub loads: ZoneLoads,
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

pub(super) const XC7_FF_BUCKET: &str = "SLICE_FFX";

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
) -> Result<RowDemand, PlacerError> {
    let x_input_ff = (ctx.chipdb().uarch() == XILINX_UARCH).then(|| ctx.id(XC7_FF_BUCKET));
    let mut demand = RowDemand::default();
    for &c in rows {
        let mut footprint = Footprint::default();
        let children = cluster_children(ctx, c);
        let bucket = ctx.resolve_bucket(ctx.design.cell(c).cell_type);
        if children.is_empty() && Some(bucket) == x_input_ff {
            footprint.add(0, resources.index_of(SiteResource::XInput { ff: bucket })?);
        }
        for member in std::iter::once(c).chain(children) {
            let offset = ctx.cluster_offset(member);
            if offset.x != 0 {
                return Err(failed(format!(
                        "land_use keeps a cluster in one tile column, but {} is {} columns from its root {}",
                        ctx.name_of(ctx.design.cell(member).name),
                        offset.x,
                        ctx.name_of(ctx.design.cell(c).name)
                    )));
            }
            let bucket = ctx.resolve_bucket(ctx.design.cell(member).cell_type);
            footprint.add(offset.y, resources.index_of(SiteResource::Bucket(bucket))?);
        }
        demand.push(footprint);
    }
    Ok(demand)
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
    tiles: &TileCapacity,
    level: ZoneLevel,
    demand: &RowDemand,
    seed: u64,
    noise: f64,
) -> Result<Assignment, PlacerError> {
    let zones = level.zones() as u32;
    let loads = level.loads(tiles, demand);
    let rows: Vec<Vec<u32>> = (0..demand.rows())
        .map(|i| {
            let hosts = |z: &u32| !loads.of(demand.footprint_of(i), *z).is_empty();
            (0..zones).filter(hosts).collect()
        })
        .collect();
    let support = Support::new(&rows, demand, &loads, level.nx)?;
    let mut p = vec![0.0; support.entries()];
    for i in 0..demand.rows() {
        let range = support.row(i);
        let mut total = 0.0;
        for e in range.clone() {
            let jitter = 1.0 + noise * (2.0 * splitmix(seed ^ ((i as u64) << 32) ^ e as u64) - 1.0);
            p[e] = level.room(loads.of(demand.footprint_of(i), support.zone[e])) * jitter;
            total += p[e];
        }
        range.for_each(|e| p[e] /= total);
    }
    Ok(Assignment {
        level,
        loads,
        support,
        p,
    })
}

/// Children of each row's occupied coarse zones and of those within `radius` of its argmax, seeded by parent mass.
fn refine(
    coarse: &Assignment,
    tiles: &TileCapacity,
    level: ZoneLevel,
    demand: &RowDemand,
    radius: usize,
) -> Result<Assignment, PlacerError> {
    let loads = level.loads(tiles, demand);
    let fx = coarse.level.zw / level.zw;
    let fy = coarse.level.zh / level.zh;
    let rows: Vec<(Vec<u32>, Vec<f64>)> = (0..coarse.support.rows())
        .into_par_iter()
        .map(|i| {
            let range = coarse.support.row(i);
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
                        let taken = loads.of(demand.footprint_of(i), z);
                        if !taken.is_empty() {
                            zones.push(z);
                            mass.push((parent_p + PROLONG_FLOOR) * level.room(taken));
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
    let cells = coarse.support.mass.clone();
    let support = Support::weighted(&zones, demand, cells, &loads, level.nx)?;
    let p = masses.into_iter().flatten().collect();
    Ok(Assignment {
        level,
        loads,
        support,
        p,
    })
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
            let mut by_offset: BTreeMap<i32, Vec<f64>> = BTreeMap::new();
            for pull in &inter.shifted[i] {
                let j = pull.row as usize;
                for (acc, m) in pull_x.iter_mut().zip(&mx[j * nx..(j + 1) * nx]) {
                    *acc += pull.weight * m;
                }
                let pull_y = by_offset.entry(pull.dy).or_insert_with(|| vec![0.0; ny]);
                for (acc, m) in pull_y.iter_mut().zip(&my[j * ny..(j + 1) * ny]) {
                    *acc += pull.weight * m;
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
            let mut away = vec![0.0; ny];
            for (dy, mass) in &by_offset {
                let seen: Vec<f64> = asg.level.row_y.iter().map(|y| y + f64::from(*dy)).collect();
                l1_transform_at(&seen, &asg.level.row_y, mass, &mut away);
                t[1].iter_mut().zip(&away).for_each(|(sum, d)| *sum += d);
            }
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
fn prune(asg: &mut Assignment, demand: &RowDemand) -> Result<(), PlacerError> {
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
    let cells = std::mem::take(&mut asg.support.mass);
    asg.support = Support::weighted(&zones, demand, cells, &asg.loads, asg.level.nx)?;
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

/// Returns the price per `(zone, resource)`, laid out like `ZoneLevel::cap`, of the last
/// converged projection.
fn anneal(
    asg: &mut Assignment,
    demand: &RowDemand,
    inter: &Interaction,
    cfg: &LandUseCfg,
    groups: Option<&SliceGroups>,
    depth: usize,
) -> Result<Vec<f64>, PlacerError> {
    let k = asg.level.k;
    let entries = asg.support.entries();
    let mut duals = Duals::zero(asg.support.rows(), asg.level.zones(), k);
    duals.slices = groups.map(|g| g.free_slices(&asg.level));
    let mut prices = vec![0.0; duals.v.len()];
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
                ZoneLimits {
                    loads: &asg.loads,
                    cap: &asg.level.cap,
                    k,
                },
                &logits,
                &mut duals,
                &cfg.sinkhorn,
                &mut next,
            );
            match outcome {
                SinkhornOutcome::Converged {
                    sweeps: s,
                    overload: o,
                } => {
                    (sweeps, overload) = (s, o);
                    let price_per_nat = spread / (cfg.anneal.step * gamma);
                    prices = duals.v.iter().map(|v| v.abs() * price_per_nat).collect();
                }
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
        prune(asg, demand)?;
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
    Ok(prices)
}

/// Gives each tile the price of its zone for every resource that the tile itself offers.
fn site_prices(
    tiles: &TileCapacity,
    level: &ZoneLevel,
    resources: &Resources,
    zone_prices: &[f64],
) -> SitePrices {
    let (width, height, k) = (tiles.width as i32, tiles.height as i32, tiles.k);
    let maps = resources
        .items
        .iter()
        .enumerate()
        .map(|(r, &resource)| {
            let prices = (0..height)
                .flat_map(|y| (0..width).map(move |x| (x, y)))
                .zip(tiles.cap.chunks_exact(k))
                .map(|((x, y), cap)| {
                    let (zx, zy) = level.zone_of_tile(x, y);
                    (cap[r] > 0.0).then(|| zone_prices[level.zone(zx, zy) as usize * k + r])
                })
                .collect();
            (resource, PriceMap::new(width, height, prices))
        })
        .collect();
    SitePrices { maps }
}

fn row_of(ctx: &Context, cell_row: &FxHashMap<CellId, u32>, c: CellId) -> Option<u32> {
    let cell = ctx.design.cell(c);
    cell_row
        .get(&c)
        .or_else(|| cell.cluster.and_then(|r| cell_row.get(&r)))
        .copied()
}

/// A row's target at the cell's height in its cluster, or a bound cell's tile.
fn cell_xy(
    ctx: &Context,
    cell_row: &FxHashMap<CellId, u32>,
    (x, y): (&[f64], &[f64]),
    c: CellId,
) -> Option<(f64, f64)> {
    match row_of(ctx, cell_row, c) {
        Some(i) => {
            let above = f64::from(ctx.cluster_offset(c).y);
            Some((x[i as usize], y[i as usize] + above))
        }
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
    demand: &RowDemand,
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
    sets.contract(asg, demand, inter)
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

/// Legalises the targets. `EISENJOCH_LU_LUT6` then moves the lone LUTs to their xN6LUT.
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

pub fn place_land_use(ctx: &mut Context, cfg: &LandUseCfg) -> Result<SitePrices, PlacerError> {
    let mut cfg = cfg.clone();
    cfg.apply_env_overrides();
    let cfg = &cfg;
    log::info!("[land_use] {cfg:?}");
    let started = Instant::now();
    ctx.reseed_rng(cfg.seed);
    let (_, rows) = init::collect_movable_cells(ctx);
    if rows.is_empty() {
        PlacerPipeline::validate(ctx)?;
        return Ok(SitePrices::default());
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
    let (asg, groups, zone_prices) = pool.install(|| -> Result<_, PlacerError> {
        let mut asg = initial_assignment(
            &tiles,
            ZoneLevel::build(&tiles, sizes[0].0, sizes[0].1),
            &demand,
            cfg.seed,
            cfg.init_noise,
        )?;
        let mut zone_prices = anneal(&mut asg, &demand, &inter, cfg, None, 0)?;
        let mut groups: Option<SliceGroups> = None;
        if let Some(sets) = sets.filter(|s| s.short_of_slices(&asg, cfg.sinkhorn.tolerance)) {
            let (grouped, grouped_inter, slices) =
                group_into_slices(sets, asg, &demand, &inter, cfg)?;
            (asg, inter) = (grouped, grouped_inter);
            zone_prices = anneal(&mut asg, &slices.demand, &inter, cfg, Some(&slices), 0)?;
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
            let level = ZoneLevel::build(&tiles, zw, zh);
            let demand = groups.as_ref().map_or(&demand, |groups| &groups.demand);
            asg = refine(&asg, &tiles, level, demand, cfg.support_radius)?;
            zone_prices = anneal(&mut asg, demand, &inter, cfg, groups.as_ref(), depth)?;
        }
        Ok((asg, groups, zone_prices))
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
    PlacerPipeline::validate(ctx)?;
    Ok(site_prices(&tiles, &asg.level, &resources, &zone_prices))
}

#[cfg(test)]
mod tests {
    use super::super::config::SinkhornCfg;
    use super::*;
    use crate::common::IdString;
    use faer::sparse::SparseColMat;
    use rstest::rstest;

    const SITE: SiteResource = SiteResource::Bucket(IdString(1));
    const PULLS: [f64; 3] = [1.0, 2.0, 4.0];
    const MEDIAN_PULL: f64 = PULLS[1];

    fn one_unit_rows(rows: usize) -> RowDemand {
        let mut demand = RowDemand::default();
        for _ in 0..rows {
            let mut footprint = Footprint::default();
            footprint.add(0, 0);
            demand.push(footprint);
        }
        demand
    }

    /// Anneals one row per pull on two one-tile zones, every row pulled toward zone 0.
    fn anneal_two_zones(cap: [f64; 2], cfg: &LandUseCfg) -> (Assignment, [f64; 2]) {
        let tiles = TileCapacity {
            width: 2,
            height: 1,
            k: 1,
            cap: cap.to_vec(),
        };
        let resources = Resources { items: vec![SITE] };
        let demand = one_unit_rows(PULLS.len());
        let inter = Interaction {
            a: SparseColMat::try_new_from_triplets(PULLS.len(), PULLS.len(), &[]).unwrap(),
            shifted: vec![Vec::new(); PULLS.len()],
            fixed: PULLS
                .iter()
                .map(|&weight| vec![interaction::FixedPull { x: 0, y: 0, weight }])
                .collect(),
            stats: interaction::NetStats::default(),
        };
        let level = ZoneLevel::build(&tiles, 1, 1);
        let mut asg = initial_assignment(&tiles, level, &demand, cfg.seed, cfg.init_noise).unwrap();
        let zone_prices = anneal(&mut asg, &demand, &inter, cfg, None, 0).unwrap();
        let prices = site_prices(&tiles, &asg.level, &resources, &zone_prices);
        let map = prices.of(SITE).unwrap();
        let price = [0, 1].map(|x| map.at(x, 0).unwrap());
        (asg, price)
    }

    /// `gammas` is start, growth and maximum. No zone hardness ends the schedule early.
    fn schedule(gammas: [f64; 3], step: f64, max_sweeps: usize) -> LandUseCfg {
        let mut cfg = LandUseCfg::default();
        [
            cfg.anneal.gamma_start,
            cfg.anneal.gamma_growth,
            cfg.anneal.gamma_max,
        ] = gammas;
        cfg.anneal.step = step;
        cfg.anneal.hard_fraction = f64::INFINITY;
        cfg.anneal.inner_max = 200;
        cfg.anneal.inner_tolerance = 1e-12;
        cfg.sinkhorn = SinkhornCfg {
            max_sweeps,
            tolerance: 1e-9,
        };
        cfg
    }

    #[rstest]
    #[case::one_gamma([1.0, 2.0, 1.0], 1.0, 500, [1.0, 3.0], 1.0)]
    #[case::grown_gamma([1.0, 2.0, 4.0], 1.0, 500, [1.0, 3.0], 4.0)]
    #[case::damped_step([1.0, 2.0, 4.0], 0.5, 500, [1.0, 3.0], 4.0)]
    #[case::exhausted_after_first_gamma([1.0, 4.0, 4.0], 1.0, 3, [2.5, 3.0], 1.0)]
    fn zone_odds_follow_pull_plus_price(
        #[case] gammas: [f64; 3],
        #[case] step: f64,
        #[case] max_sweeps: usize,
        #[case] cap: [f64; 2],
        #[case] last_converged_gamma: f64,
    ) {
        let (asg, price) = anneal_two_zones(cap, &schedule(gammas, step, max_sweeps));
        let beta = last_converged_gamma / MEDIAN_PULL;
        for (i, pull) in PULLS.iter().enumerate() {
            let p = &asg.p[asg.support.row(i)];
            let odds = (p[0] / p[1]).ln();
            let want = -beta * (price[0] - (pull + price[1]));
            assert!((odds - want).abs() < 1e-6, "row {i}: {odds} != {want}");
        }
    }

    #[rstest]
    #[case::over_demanded([1.0, 3.0], true)]
    #[case::below_capacity([3.0, 3.0], false)]
    fn only_an_over_demanded_zone_has_a_price(#[case] cap: [f64; 2], #[case] priced: bool) {
        let (_, price) = anneal_two_zones(cap, &schedule([1.0, 2.0, 1.0], 1.0, 500));
        assert_eq!(price[0] > 0.0, priced, "{price:?}");
        assert_eq!(price[1], 0.0);
    }

    #[rstest]
    #[case::priced_zone(0, 0, Some(5.0))]
    #[case::free_zone(2, 1, Some(0.0))]
    #[case::no_capacity_in_priced_zone(1, 1, None)]
    #[case::no_capacity_in_free_zone(2, 0, None)]
    #[case::left_of_grid(-1, 0, None)]
    #[case::right_of_grid(3, 0, None)]
    #[case::above_grid(0, -1, None)]
    #[case::below_grid(0, 2, None)]
    fn a_tile_has_a_price_only_where_it_has_capacity(
        #[case] x: i32,
        #[case] y: i32,
        #[case] want: Option<f64>,
    ) {
        let tiles = TileCapacity {
            width: 3,
            height: 2,
            k: 1,
            cap: vec![1.0, 1.0, 0.0, 1.0, 0.0, 1.0],
        };
        let resources = Resources { items: vec![SITE] };
        let level = ZoneLevel::build(&tiles, 2, 2);
        let prices = site_prices(&tiles, &level, &resources, &[5.0, 0.0]);
        assert_eq!(prices.of(SITE).unwrap().at(x, y), want);
    }

    fn uniform_tiles(side: usize) -> TileCapacity {
        TileCapacity {
            width: side,
            height: side,
            k: 1,
            cap: vec![1.0; side * side],
        }
    }

    #[rstest]
    #[case::occupied_far_from_the_argmax(0.4, true)]
    #[case::below_the_prolongation_floor(1e-4, false)]
    fn refinement_keeps_the_occupied_parents(#[case] far_mass: f64, #[case] kept: bool) {
        let tiles = uniform_tiles(16);
        let level = |zone| ZoneLevel::build(&tiles, zone, zone);
        let demand = one_unit_rows(1);
        let loads = level(4).loads(&tiles, &demand);
        let coarse = Assignment {
            level: level(4),
            support: Support::new(&[vec![0, 15]], &demand, &loads, 4).unwrap(),
            loads,
            p: vec![1.0 - far_mass, far_mass],
        };
        let fine = refine(&coarse, &tiles, level(2), &demand, 1).unwrap();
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
        let demand = one_unit_rows(rows);
        let loads = ZoneLoads::new(1, zones, |_, _| Vec::new());
        let support =
            Support::weighted(&vec![every_zone; rows], &demand, mass, &loads, zones).unwrap();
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
        let loads = ZoneLoads::new(1, 2, |_, _| Vec::new());
        let support = Support::new(&[vec![0, 1]], &one_unit_rows(1), &loads, 2).unwrap();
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
