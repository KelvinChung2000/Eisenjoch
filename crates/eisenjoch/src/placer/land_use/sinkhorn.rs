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
}

impl Support {
    /// Fails when a row has no zone.
    pub(super) fn new(
        rows: &[Vec<u32>],
        demand: Vec<Demand>,
        zones: usize,
    ) -> Result<Self, PlacerError> {
        assert_eq!(rows.len(), demand.len());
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

    #[cfg(test)]
    fn col(&self, c: usize) -> &[usize] {
        &self.col_entry[self.col_ptr[c]..self.col_ptr[c + 1]]
    }

    /// Column `c`'s slices of `col_values` (indexed like `col_entry`), rows and demands.
    fn col_slices<'a>(
        &'a self,
        c: usize,
        col_values: &'a [f64],
    ) -> (&'a [f64], &'a [u32], &'a [Demand]) {
        let range = self.col_ptr[c]..self.col_ptr[c + 1];
        (
            &col_values[range.clone()],
            &self.col_row[range.clone()],
            &self.col_demand[range],
        )
    }
}

/// Log-domain dual potentials: `u` per row, `v <= 0` per `(zone, resource)`.
pub(super) struct Duals {
    pub u: Vec<f64>,
    pub v: Vec<f64>,
}

impl Duals {
    pub(super) fn zero(rows: usize, zones: usize, k: usize) -> Self {
        Self {
            u: vec![0.0; rows],
            v: vec![0.0; zones * k],
        }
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
    let mut last_overload = f64::INFINITY;
    for sweep in 1..=cfg.max_sweeps {
        let v = &duals.v;
        duals
            .u
            .par_iter_mut()
            .enumerate()
            .for_each_init(Vec::new, |shifted, (i, u)| {
                let d = support.demand[i];
                let range = support.row(i);
                shifted.clear();
                shifted.extend(range.map(|e| logits[e] + shift(v, k, support.zone[e], d)));
                let peak = shifted.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let sum: f64 = shifted.iter().map(|&x| (x - peak).exp()).sum();
                *u = -(peak + sum.ln());
            });
        let u = &duals.u;
        let v = &duals.v;
        let columns: Vec<(f64, [f64; MAX_RESOURCES])> =
            support
                .col_zone
                .par_iter()
                .enumerate()
                .map_init(Vec::new, |mass, (c, &z)| {
                    let (col_logits, rows, demands) = support.col_slices(c, &col_logits);
                    mass.clear();
                    mass.extend(col_logits.iter().zip(rows).zip(demands).map(
                        |((&logit, &i), &d)| (logit + u[i as usize] + shift(v, k, z, d)).exp(),
                    ));
                    let load = |mass: &[f64], r: usize| -> f64 {
                        demands
                            .iter()
                            .zip(mass)
                            .filter(|&(d, _)| d.contains(r))
                            .map(|(_, &m)| m)
                            .sum()
                    };
                    let z = z as usize;
                    let cap = &cap[z * k..(z + 1) * k];
                    let overload = (0..k)
                        .filter(|&r| cap[r] > 0.0)
                        .map(|r| load(mass, r) / cap[r] - 1.0)
                        .fold(0.0, f64::max);
                    let mut vz = [0.0; MAX_RESOURCES];
                    vz[..k].copy_from_slice(&v[z * k..(z + 1) * k]);
                    for r in 0..k {
                        let lr = load(mass, r);
                        if (lr > cap[r] || vz[r] < 0.0) && lr > 0.0 {
                            let next = (vz[r] + (cap[r] / lr).ln()).min(0.0);
                            let scale = (next - vz[r]).exp();
                            for (m, d) in mass.iter_mut().zip(demands) {
                                if d.contains(r) {
                                    *m *= scale;
                                }
                            }
                            vz[r] = next;
                        }
                    }
                    (overload, vz)
                })
                .collect();
        let overload = columns.iter().map(|c| c.0).fold(0.0, f64::max);
        last_overload = overload;
        if overload <= cfg.tolerance {
            p.par_iter_mut().enumerate().for_each(|(e, pe)| {
                let i = support.entry_row[e] as usize;
                *pe = (logits[e] + u[i] + shift(v, k, support.zone[e], support.demand[i])).exp();
            });
            return SinkhornOutcome::Converged {
                sweeps: sweep,
                overload,
            };
        }
        for (&z, (_, vz)) in support.col_zone.iter().zip(&columns) {
            let z = z as usize;
            duals.v[z * k..(z + 1) * k].copy_from_slice(&vz[..k]);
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
