use std::ops::Range;

use rayon::prelude::*;

use crate::placer::PlacerError;

use super::config::SinkhornCfg;
use super::failed;
use super::zones::{Demand, MAX_RESOURCES};

/// The sparse pattern of the soft assignment, indexed by row (CSR) and by occupied zone.
/// Column `c` lists the entries of zone `col_zone[c]`; zones with no entry have no column.
/// `col_row` and `col_demand` hold each column entry's row and demand in column order.
pub(super) struct Support {
    pub row_ptr: Vec<usize>,
    pub zone: Vec<u32>,
    pub entry_row: Vec<u32>,
    col_zone: Vec<u32>,
    col_ptr: Vec<usize>,
    col_entry: Vec<usize>,
    col_row: Vec<u32>,
    col_demand: Vec<Demand>,
    pub demand: Vec<Demand>,
    /// Cells per row: a merged row stands for several cells with one assignment.
    pub mass: Vec<f64>,
    col_mass: Vec<f64>,
}

impl Support {
    /// One cell per row. Fails when a row has no zone.
    pub(super) fn new(
        rows: &[Vec<u32>],
        demand: Vec<Demand>,
        zones: usize,
    ) -> Result<Self, PlacerError> {
        let mass = vec![1.0; rows.len()];
        Self::weighted(rows, demand, mass, zones)
    }

    /// `mass` cells per row. Fails when a row has no zone.
    pub(super) fn weighted(
        rows: &[Vec<u32>],
        demand: Vec<Demand>,
        mass: Vec<f64>,
        zones: usize,
    ) -> Result<Self, PlacerError> {
        assert_eq!(rows.len(), demand.len());
        assert_eq!(rows.len(), mass.len());
        let mut row_ptr = Vec::with_capacity(rows.len() + 1);
        row_ptr.push(0);
        let mut zone = Vec::new();
        let mut entry_row = Vec::new();
        let mut col_count = vec![0usize; zones];
        for (i, r) in rows.iter().enumerate() {
            if r.is_empty() {
                return Err(failed(format!(
                    "land_use row {i} has no zone with capacity for its demand"
                )));
            }
            for &z in r {
                zone.push(z);
                entry_row.push(i as u32);
                col_count[z as usize] += 1;
            }
            row_ptr.push(zone.len());
        }
        let col_zone: Vec<u32> = (0..zones as u32)
            .filter(|&z| col_count[z as usize] > 0)
            .collect();
        let mut col_ptr = Vec::with_capacity(col_zone.len() + 1);
        col_ptr.push(0);
        let mut fill = vec![0usize; zones];
        let mut end = 0;
        for &z in &col_zone {
            fill[z as usize] = end;
            end += col_count[z as usize];
            col_ptr.push(end);
        }
        let mut col_entry = vec![0usize; zone.len()];
        for (e, &z) in zone.iter().enumerate() {
            col_entry[fill[z as usize]] = e;
            fill[z as usize] += 1;
        }
        let col_row: Vec<u32> = col_entry.iter().map(|&e| entry_row[e]).collect();
        let col_demand = col_row.iter().map(|&i| demand[i as usize]).collect();
        let col_mass = col_row.iter().map(|&i| mass[i as usize]).collect();
        Ok(Self {
            row_ptr,
            zone,
            entry_row,
            col_zone,
            col_ptr,
            col_entry,
            col_row,
            col_demand,
            demand,
            mass,
            col_mass,
        })
    }

    pub(super) fn rows(&self) -> usize {
        self.demand.len()
    }

    pub(super) fn entries(&self) -> usize {
        self.zone.len()
    }

    pub(super) fn row(&self, i: usize) -> Range<usize> {
        self.row_ptr[i]..self.row_ptr[i + 1]
    }

    /// Cells of the row that entry `e` belongs to.
    pub(super) fn entry_mass(&self, e: usize) -> f64 {
        self.mass[self.entry_row[e] as usize]
    }

    #[cfg(test)]
    fn col(&self, c: usize) -> &[usize] {
        &self.col_entry[self.col_ptr[c]..self.col_ptr[c + 1]]
    }

    fn col_range(&self, c: usize) -> Range<usize> {
        self.col_ptr[c]..self.col_ptr[c + 1]
    }
}

/// Log-domain dual potentials: `u` per row, `v <= 0` per `(zone, resource)` and optional slice prices.
pub(super) struct Duals {
    u: Vec<f64>,
    pub v: Vec<f64>,
    pub slices: Option<SlicePrice>,
}

impl Duals {
    pub(super) fn zero(rows: usize, zones: usize, k: usize) -> Self {
        Self {
            u: vec![0.0; rows],
            v: vec![0.0; zones * k],
            slices: None,
        }
    }

    /// Scales the capacity duals, as they grow in proportion to `beta`.
    pub(super) fn scale(&mut self, factor: f64) {
        let prices = self.slices.iter_mut().flat_map(|s| &mut s.price);
        self.v.iter_mut().chain(prices).for_each(|v| *v *= factor);
    }
}

/// Slices as a weighted resource with a capped price: entry `e` takes `weight[e]` slices of its zone.
/// `price` holds one log-domain dual per zone in `[floor, 0]`; a zone at the floor may stay overloaded.
pub(super) struct SlicePrice {
    pub weight: Vec<f64>,
    pub cap: Vec<f64>,
    pub floor: f64,
    pub price: Vec<f64>,
}

impl SlicePrice {
    /// The price in `[floor, 0]` at which the load of a zone meets `cap`. `taken` holds each entry's
    /// log mass at price `now` and its slices.
    fn balance(&self, taken: &[(f64, f64)], cap: f64, now: f64) -> f64 {
        const MAX_STEPS: usize = 50;
        const TOLERANCE: f64 = 1e-6;
        let excess_and_slope = |s: f64| {
            taken
                .iter()
                .fold((-cap, 0.0), |(load, slope), &(log_mass, w)| {
                    let x = w * (log_mass + (s - now) * w).exp();
                    (load + x, slope + x * w)
                })
        };
        if excess_and_slope(0.0).0 <= 0.0 {
            return 0.0;
        }
        if excess_and_slope(self.floor).0 >= 0.0 {
            return self.floor;
        }
        let (mut low, mut high) = (self.floor, 0.0);
        let mut s = now;
        for _ in 0..MAX_STEPS {
            let (excess, slope) = excess_and_slope(s);
            if excess.abs() <= TOLERANCE * cap {
                break;
            }
            if excess > 0.0 {
                high = s;
            } else {
                low = s;
            }
            let newton = s - excess / slope;
            s = if newton > low && newton < high {
                newton
            } else {
                f64::midpoint(low, high)
            };
        }
        s
    }
}

/// One dual step of a zone, with the overload it started from.
struct ColumnStep {
    overload: f64,
    v: [f64; MAX_RESOURCES],
    slice_price: f64,
}

struct ColumnSlices<'a> {
    prices: &'a SlicePrice,
    weights: &'a [f64],
    zone: usize,
}

/// The entries of one zone at its duals `v`. `log_mass` includes the duals but not the `cells` of each row.
struct Column<'a> {
    log_mass: &'a [f64],
    cells: &'a [f64],
    demands: &'a [Demand],
    cap: &'a [f64],
    v: &'a [f64],
    slices: Option<ColumnSlices<'a>>,
}

impl Column<'_> {
    fn load(&self, mass: &[f64], r: usize) -> f64 {
        self.demands
            .iter()
            .zip(mass)
            .filter(|&(d, _)| d.contains(r))
            .map(|(_, &m)| m)
            .sum()
    }

    fn overload(&self, mass: &[f64]) -> f64 {
        let overload = (0..self.cap.len())
            .filter(|&r| self.cap[r] > 0.0)
            .map(|r| self.load(mass, r) / self.cap[r] - 1.0)
            .fold(0.0, f64::max);
        match &self.slices {
            Some(ColumnSlices {
                prices,
                weights,
                zone,
            }) if prices.price[*zone] > prices.floor && prices.cap[*zone] > 0.0 => {
                let taken: f64 = mass.iter().zip(*weights).map(|(m, w)| m * w).sum();
                overload.max(taken / prices.cap[*zone] - 1.0)
            }
            _ => overload,
        }
    }

    /// Balances the resources one after the other, then the slices. `mass` is scratch space.
    fn step(&self, mass: &mut Vec<f64>) -> ColumnStep {
        mass.clear();
        mass.extend(
            self.log_mass
                .iter()
                .zip(self.cells)
                .map(|(&m, cells)| cells * m.exp()),
        );
        let overload = self.overload(mass);
        let k = self.cap.len();
        let mut v = [0.0; MAX_RESOURCES];
        v[..k].copy_from_slice(self.v);
        for (r, &cap) in self.cap.iter().enumerate() {
            let load = self.load(mass, r);
            if (load > cap || v[r] < 0.0) && load > 0.0 {
                let next = (v[r] + (cap / load).ln()).min(0.0);
                let scale = (next - v[r]).exp();
                for (m, d) in mass.iter_mut().zip(self.demands) {
                    if d.contains(r) {
                        *m *= scale;
                    }
                }
                v[r] = next;
            }
        }
        ColumnStep {
            overload,
            v,
            slice_price: self
                .slices
                .as_ref()
                .map_or(0.0, |slices| self.slice_price(slices, &v)),
        }
    }

    /// The slice price at the stepped duals `v`. A zone without slices has no price.
    fn slice_price(&self, slices: &ColumnSlices, v: &[f64; MAX_RESOURCES]) -> f64 {
        let cap = slices.prices.cap[slices.zone];
        if cap <= 0.0 {
            return 0.0;
        }
        let taken: Vec<(f64, f64)> = self
            .log_mass
            .iter()
            .zip(self.cells)
            .zip(self.demands)
            .zip(slices.weights)
            .filter(|&(_, &w)| w > 0.0)
            .map(|(((&m, &cells), &d), &w)| {
                let moved: f64 = d.iter().map(|r| v[r] - self.v[r]).sum();
                (m + cells.ln() + moved, w)
            })
            .collect();
        slices
            .prices
            .balance(&taken, cap, slices.prices.price[slices.zone])
    }
}

pub(super) enum SinkhornOutcome {
    /// `p` holds the projection: rows sum to 1 and no column exceeds the tolerance.
    Converged { sweeps: usize, overload: f64 },
    /// The sweep budget ran out; `p` is untouched.
    Exhausted { overload: f64 },
}

fn shift(v: &[f64], k: usize, z: u32, demand: Demand) -> f64 {
    demand.iter().map(|r| v[z as usize * k + r]).sum()
}

/// Project `exp(logits)` onto rows summing to 1 and per-resource column load at most `cap`,
/// by block dual ascent (Dykstra's form for KL). Ends on a row step, so rows are exact.
/// Writes `p` only when the overload falls within `cfg.tolerance` inside `cfg.max_sweeps` sweeps.
pub(super) fn sinkhorn(
    support: &Support,
    logits: &[f64],
    cap: &[f64],
    k: usize,
    duals: &mut Duals,
    cfg: &SinkhornCfg,
    p: &mut [f64],
) -> SinkhornOutcome {
    assert_eq!(logits.len(), support.entries());
    assert_eq!(p.len(), support.entries());
    assert_eq!(cap.len(), duals.v.len());
    let col_logits: Vec<f64> = support.col_entry.par_iter().map(|&e| logits[e]).collect();
    let col_weight: Option<Vec<f64>> = duals.slices.as_ref().map(|s| {
        let weight = &s.weight;
        support.col_entry.par_iter().map(|&e| weight[e]).collect()
    });
    let mut last_overload = f64::INFINITY;
    for sweep in 1..=cfg.max_sweeps {
        let v = &duals.v;
        let slices = duals.slices.as_ref();
        let slice_shift =
            |e: usize| slices.map_or(0.0, |s| s.weight[e] * s.price[support.zone[e] as usize]);
        duals
            .u
            .par_iter_mut()
            .enumerate()
            .for_each_init(Vec::new, |shifted, (i, u)| {
                let d = support.demand[i];
                let range = support.row(i);
                shifted.clear();
                shifted.extend(
                    range.map(|e| logits[e] + shift(v, k, support.zone[e], d) + slice_shift(e)),
                );
                let peak = shifted.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let sum: f64 = shifted.iter().map(|&x| (x - peak).exp()).sum();
                *u = -(peak + sum.ln());
            });
        let u = &duals.u;
        let columns: Vec<ColumnStep> =
            support
                .col_zone
                .par_iter()
                .enumerate()
                .map_init(
                    <(Vec<f64>, Vec<f64>)>::default,
                    |(log_mass, mass), (c, &z)| {
                        let col = support.col_range(c);
                        let rows = &support.col_row[col.clone()];
                        let demands = &support.col_demand[col.clone()];
                        let slices = slices.zip(col_weight.as_ref().map(|w| &w[col.clone()]));
                        log_mass.clear();
                        log_mass.extend(
                            col_logits[col.clone()].iter().zip(rows).zip(demands).map(
                                |((&logit, &i), &d)| logit + u[i as usize] + shift(v, k, z, d),
                            ),
                        );
                        if let Some((s, weights)) = slices {
                            let price = s.price[z as usize];
                            for (m, &w) in log_mass.iter_mut().zip(weights) {
                                *m += w * price;
                            }
                        }
                        let zone = z as usize;
                        let column = Column {
                            log_mass,
                            cells: &support.col_mass[col.clone()],
                            demands,
                            cap: &cap[zone * k..(zone + 1) * k],
                            v: &v[zone * k..(zone + 1) * k],
                            slices: slices.map(|(prices, weights)| ColumnSlices {
                                prices,
                                weights,
                                zone,
                            }),
                        };
                        column.step(mass)
                    },
                )
                .collect();
        let overload = columns.iter().map(|c| c.overload).fold(0.0, f64::max);
        last_overload = overload;
        if overload <= cfg.tolerance {
            p.par_iter_mut().enumerate().for_each(|(e, pe)| {
                let i = support.entry_row[e] as usize;
                let zone_shift = shift(v, k, support.zone[e], support.demand[i]);
                *pe = (logits[e] + u[i] + zone_shift + slice_shift(e)).exp();
            });
            return SinkhornOutcome::Converged {
                sweeps: sweep,
                overload,
            };
        }
        for (&z, step) in support.col_zone.iter().zip(&columns) {
            let z = z as usize;
            duals.v[z * k..(z + 1) * k].copy_from_slice(&step.v[..k]);
            if let Some(s) = duals.slices.as_mut() {
                s.price[z] = step.slice_price;
            }
        }
    }
    SinkhornOutcome::Exhausted {
        overload: last_overload,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    fn lcg(state: &mut u64) -> f64 {
        *state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (*state >> 11) as f64 / (1u64 << 53) as f64
    }

    #[rstest]
    #[case::binding(100.0, 0.0, false)]
    #[case::at_the_floor(0.5, 0.0, true)]
    #[case::from_a_price_beyond_the_exponent_range(1e5, -2000.0, false)]
    fn slice_load_meets_capacity_unless_the_price_is_capped(
        #[case] cap_price: f64,
        #[case] start_price: f64,
        #[case] overloaded: bool,
    ) {
        let (rows, zones, slices) = (40, 5, 5.0);
        let mut seed = 7_u64;
        let mut one = Demand::default();
        one.add(0).unwrap();
        let every_zone: Vec<u32> = (0..zones as u32).collect();
        let support = Support::new(&vec![every_zone; rows], vec![one; rows], zones).unwrap();
        let logits: Vec<f64> = support
            .zone
            .iter()
            .map(|&z| -3.0 * f64::from(z) + lcg(&mut seed))
            .collect();
        let weight: Vec<f64> = support
            .entry_row
            .iter()
            .map(|&i| if i % 2 == 0 { 1.0 } else { 0.125 })
            .collect();
        let mut duals = Duals::zero(rows, zones, 1);
        duals.slices = Some(SlicePrice {
            weight: weight.clone(),
            cap: vec![slices; zones],
            floor: -cap_price,
            price: vec![start_price; zones],
        });
        let cfg = SinkhornCfg {
            max_sweeps: 20_000,
            tolerance: 1e-3,
        };
        let mut p = vec![0.0; support.entries()];
        let cap = vec![rows as f64; zones];
        let outcome = sinkhorn(&support, &logits, &cap, 1, &mut duals, &cfg, &mut p);
        assert!(matches!(outcome, SinkhornOutcome::Converged { .. }));
        for i in 0..rows {
            let sum: f64 = support.row(i).map(|e| p[e]).sum();
            assert!((sum - 1.0).abs() < 1e-9, "row {i} sums to {sum}");
        }
        let mut load = vec![0.0; zones];
        for (e, &z) in support.zone.iter().enumerate() {
            load[z as usize] += p[e] * weight[e];
        }
        let limit = slices * (1.0 + cfg.tolerance);
        assert_eq!(load.iter().any(|&l| l > limit), overloaded, "{load:?}");
    }

    #[rstest]
    #[case::dense_one_resource(40, 6, 1, 1.5, 1.0, None)]
    #[case::dense_two_resources(60, 9, 2, 1.2, 5.0, None)]
    #[case::banded_tight(80, 16, 2, 1.05, 20.0, Some(4))]
    #[case::banded_sharp(50, 25, 3, 2.0, 200.0, Some(6))]
    fn rows_sum_to_one_and_columns_stay_within_capacity(
        #[case] rows: usize,
        #[case] zones: usize,
        #[case] k: usize,
        #[case] slack: f64,
        #[case] beta: f64,
        #[case] band: Option<usize>,
    ) {
        let mut seed = 0x5eed_u64 ^ (rows * zones * k) as u64;
        let demand: Vec<Demand> = (0..rows)
            .map(|i| {
                let mut d = Demand::default();
                d.add(i % k).unwrap();
                if k > 1 && i % 3 == 0 {
                    d.add((i + 1) % k).unwrap();
                }
                d
            })
            .collect();
        let support_rows: Vec<Vec<u32>> = (0..rows)
            .map(|i| match band {
                None => (0..zones as u32).collect(),
                Some(w) => {
                    let start = (i * zones / rows).min(zones - w);
                    (start as u32..(start + w) as u32).collect()
                }
            })
            .collect();
        let mut cap = vec![0.0; zones * k];
        for r in 0..k {
            let users = demand.iter().filter(|d| d.contains(r)).count() as f64;
            for z in 0..zones {
                cap[z * k + r] = (slack * users / zones as f64).ceil();
            }
        }
        let support = Support::new(&support_rows, demand, zones).unwrap();
        let logits: Vec<f64> = (0..support.entries())
            .map(|_| -beta * lcg(&mut seed))
            .collect();
        let mut duals = Duals::zero(rows, zones, k);
        let cfg = SinkhornCfg {
            max_sweeps: 20_000,
            tolerance: 1e-3,
        };
        let mut p = vec![0.0; support.entries()];
        let outcome = sinkhorn(&support, &logits, &cap, k, &mut duals, &cfg, &mut p);
        assert!(
            matches!(outcome, SinkhornOutcome::Converged { .. }),
            "Sinkhorn did not converge"
        );
        for i in 0..rows {
            let sum: f64 = support.row(i).map(|e| p[e]).sum();
            assert!((sum - 1.0).abs() < 1e-9, "row {i} sums to {sum}");
        }
        for (c, &z) in support.col_zone.iter().enumerate() {
            let z = z as usize;
            for r in 0..k {
                let load: f64 = support
                    .col(c)
                    .iter()
                    .filter(|&&e| support.demand[support.entry_row[e] as usize].contains(r))
                    .map(|&e| p[e])
                    .sum();
                assert!(
                    load <= cap[z * k + r] * (1.0 + cfg.tolerance) + 1e-12,
                    "zone {z} resource {r} load {load} over capacity {}",
                    cap[z * k + r]
                );
            }
        }
    }
}
