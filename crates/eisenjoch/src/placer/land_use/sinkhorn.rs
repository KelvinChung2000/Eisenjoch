use std::ops::Range;

use rayon::prelude::*;

use crate::placer::PlacerError;

use super::config::SinkhornCfg;
use super::failed;
use super::zones::{Load, RowDemand, Units, ZoneLoads};

/// The sparse pattern of the soft assignment, indexed by row (CSR) and by strip.
/// A strip is one column of zones. A row's load can cross zones only inside its strip.
pub(super) struct Support {
    pub row_ptr: Vec<usize>,
    pub zone: Vec<u32>,
    pub entry_row: Vec<u32>,
    /// Cells per row: a merged row stands for several cells with one assignment.
    pub mass: Vec<f64>,
    entry_loads: Vec<LoadSpan>,
    strips: Vec<Strip>,
}

/// Where the loads of one entry lie in the [`ZoneLoads`].
#[derive(Clone, Copy)]
struct LoadSpan {
    first: u32,
    count: u32,
}

impl LoadSpan {
    fn of(self, loads: &ZoneLoads) -> &[Load] {
        loads.span(self.first as usize..(self.first + self.count) as usize)
    }
}

/// The entries whose root lies in one column of zones, and the zones that they load.
struct Strip {
    /// In ascending order. `rows`, `cells` and `loads` follow it.
    entries: Vec<usize>,
    rows: Vec<u32>,
    cells: Vec<f64>,
    loads: Vec<LoadSpan>,
    zones: Vec<ZoneColumn>,
}

/// The entries that load one zone, as positions in the strip with their [`Load`] index.
struct ZoneColumn {
    zone: usize,
    loads: Vec<(u32, u32)>,
}

impl Support {
    /// One cell per row. Fails when a row has no zone.
    pub(super) fn new(
        rows: &[Vec<u32>],
        demand: &RowDemand,
        loads: &ZoneLoads,
        strips: usize,
    ) -> Result<Self, PlacerError> {
        let mass = vec![1.0; rows.len()];
        Self::weighted(rows, demand, mass, loads, strips)
    }

    /// `mass` cells per row. Fails when a row has no zone. Zone `z` lies in strip `z % strips`.
    pub(super) fn weighted(
        rows: &[Vec<u32>],
        demand: &RowDemand,
        mass: Vec<f64>,
        loads: &ZoneLoads,
        strips: usize,
    ) -> Result<Self, PlacerError> {
        assert_eq!(rows.len(), demand.rows());
        assert_eq!(rows.len(), mass.len());
        let mut row_ptr = Vec::with_capacity(rows.len() + 1);
        row_ptr.push(0);
        let mut zone = Vec::new();
        let mut entry_row = Vec::new();
        for (i, r) in rows.iter().enumerate() {
            if r.is_empty() {
                return Err(failed(format!(
                    "land_use row {i} has no zone with capacity for its demand"
                )));
            }
            zone.extend_from_slice(r);
            entry_row.resize(zone.len(), i as u32);
            row_ptr.push(zone.len());
        }
        let entry_loads: Vec<LoadSpan> = entry_row
            .iter()
            .zip(&zone)
            .map(|(&row, &zone)| {
                let range = loads.range(demand.footprint_of(row as usize), zone);
                LoadSpan {
                    first: range.start as u32,
                    count: range.len() as u32,
                }
            })
            .collect();
        let mut entries: Vec<Vec<usize>> = vec![Vec::new(); strips];
        for (e, &z) in zone.iter().enumerate() {
            entries[z as usize % strips].push(e);
        }
        let strips = entries
            .into_par_iter()
            .enumerate()
            .map(|(x, entries)| {
                let mut columns: Vec<ZoneColumn> = (x..loads.zones())
                    .step_by(strips)
                    .map(|zone| ZoneColumn {
                        zone,
                        loads: Vec::new(),
                    })
                    .collect();
                for (at, &e) in entries.iter().enumerate() {
                    let LoadSpan { first, count } = entry_loads[e];
                    for index in first..first + count {
                        let target = loads.load(index).zone as usize;
                        assert_eq!(target % strips, x, "a load leaves its strip");
                        columns[target / strips].loads.push((at as u32, index));
                    }
                }
                columns.retain(|column| !column.loads.is_empty());
                Strip {
                    rows: entries.iter().map(|&e| entry_row[e]).collect(),
                    cells: entries
                        .iter()
                        .map(|&e| mass[entry_row[e] as usize])
                        .collect(),
                    loads: entries.iter().map(|&e| entry_loads[e]).collect(),
                    entries,
                    zones: columns,
                }
            })
            .collect();
        Ok(Self {
            row_ptr,
            zone,
            entry_row,
            mass,
            entry_loads,
            strips,
        })
    }

    pub(super) fn rows(&self) -> usize {
        self.row_ptr.len() - 1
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
}

/// The load of every row and the capacity it is held to, laid out `[zone * k + r]`.
#[derive(Clone, Copy)]
pub(super) struct ZoneLimits<'a> {
    pub loads: &'a ZoneLoads,
    pub cap: &'a [f64],
    pub k: usize,
}

impl<'a> ZoneLimits<'a> {
    fn cap_of(self, zone: usize) -> &'a [f64] {
        &self.cap[zone * self.k..(zone + 1) * self.k]
    }
}

/// Log-domain dual potentials: `u` per row, `v <= 0` per `(zone, resource)` and optional site prices.
pub(super) struct Duals {
    u: Vec<f64>,
    v: Vec<f64>,
    pub sites: Option<SitePrice>,
}

impl Duals {
    pub(super) fn zero(rows: usize, zones: usize, k: usize) -> Self {
        Self {
            u: vec![0.0; rows],
            v: vec![0.0; zones * k],
            sites: None,
        }
    }

    /// Scales the capacity duals, as they grow in proportion to `beta`.
    pub(super) fn scale(&mut self, factor: f64) {
        let prices = self.sites.iter_mut().flat_map(|s| &mut s.price);
        self.v.iter_mut().chain(prices).for_each(|v| *v *= factor);
    }
}

/// Sites as a weighted resource with a capped price: entry `e` takes `weight[e]` sites of the zone that
/// its root lies in.
/// `price` holds one log-domain dual per zone in `[floor, 0]`; a zone at the floor may stay overloaded.
pub(super) struct SitePrice {
    pub weight: Vec<f64>,
    pub cap: Vec<f64>,
    pub floor: f64,
    pub price: Vec<f64>,
}

impl SitePrice {
    /// The price in `[floor, 0]` at which the load of a zone meets `cap`. `taken` holds each entry's
    /// log mass at price `now` and its sites.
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

pub(super) enum SinkhornOutcome {
    /// `p` holds the projection: rows sum to 1 and no column exceeds the tolerance.
    Converged { sweeps: usize, overload: f64 },
    /// The sweep budget ran out; `p` is untouched.
    Exhausted { overload: f64 },
}

fn shift(v: &[f64], k: usize, loads: &[Load]) -> f64 {
    let priced = |load: &Load| -> f64 {
        let v = &v[load.zone as usize * k..(load.zone as usize + 1) * k];
        v.iter().zip(&load.units).map(|(v, unit)| v * unit).sum()
    };
    loads.iter().map(priced).sum()
}

const DUAL_TOLERANCE: f64 = 1e-12;

impl ZoneColumn {
    /// The units of `r` that each entry takes here, with the entry's mass.
    fn terms<'a>(
        &'a self,
        loads: &'a ZoneLoads,
        mass: &'a [f64],
        r: usize,
    ) -> impl Iterator<Item = (f64, f64)> + 'a {
        let of = self.loads.iter();
        of.map(move |&(at, load)| (loads.load(load).units[r], mass[at as usize]))
    }

    /// Expected units taken of each of the first `k` resources.
    fn used(&self, loads: &ZoneLoads, mass: &[f64], k: usize) -> Units {
        let mut used = Units::default();
        for &(at, load) in &self.loads {
            let units = &loads.load(load).units[..k];
            for (sum, unit) in used.iter_mut().zip(units) {
                *sum += unit * mass[at as usize];
            }
        }
        used
    }
}

#[expect(
    clippy::float_cmp,
    reason = "a unit near one takes the general step, which gives the same result more slowly"
)]
fn is_one_unit(unit: f64) -> bool {
    unit == 1.0
}

/// The `step` at which `sum(unit * exp(log_mass + unit * step))` equals `cap`, by Newton on its log.
/// The log is convex and rises, so every iterate after the first is on or above the root. The
/// largest term is taken out of the sum, because a far step overflows the others.
fn dual_step<I: Iterator<Item = (f64, f64)>>(terms: impl Fn() -> I, cap: f64) -> f64 {
    let mut step = 0.0;
    loop {
        let log_terms =
            || terms().map(|(unit, log_mass)| (unit, unit.ln() + log_mass + unit * step));
        let peak = log_terms().fold(f64::NEG_INFINITY, |peak, (_, log)| peak.max(log));
        let (load, slope) = log_terms().fold((0.0, 0.0), |(load, slope), (unit, log)| {
            let term = (log - peak).exp();
            (load + term, slope + unit * term)
        });
        let change = (cap.ln() - peak - f64::ln(load)) * load / slope;
        assert!(
            change.is_finite(),
            "no dual step takes log load {peak} to {cap}"
        );
        step += change;
        if change.abs() <= DUAL_TOLERANCE * step.abs().max(1.0) {
            return step;
        }
    }
}

/// The overload of a strip before its duals move, and the moved duals of each of its zones.
struct StripStep {
    overload: f64,
    duals: Vec<ZoneDuals>,
}

struct ZoneDuals {
    v: Units,
    site_price: f64,
}

/// The mass of each entry of a strip at the duals reached so far. `log` leaves out the `cells` of
/// each row, and `linear` includes them.
#[derive(Default)]
struct Mass {
    log: Vec<f64>,
    linear: Vec<f64>,
}

/// The sites that the entries of one zone take, by position in the strip.
struct ZoneSites<'a> {
    prices: &'a SitePrice,
    taken: Vec<(usize, f64)>,
}

impl Strip {
    /// The sites of the entries whose root lies in the zone of `column`.
    fn sites_in<'a>(
        &self,
        column: &ZoneColumn,
        prices: &'a SitePrice,
        root_zone: &[u32],
    ) -> ZoneSites<'a> {
        let entries = column.loads.iter().map(|&(at, _)| at as usize);
        let roots = entries.filter(|&at| root_zone[self.entries[at]] as usize == column.zone);
        let taken = roots.map(|at| (at, prices.weight[self.entries[at]]));
        ZoneSites {
            prices,
            taken: taken.filter(|&(_, weight)| weight > 0.0).collect(),
        }
    }

    /// The highest load over capacity of a resource or of the sites, unless their price is capped.
    fn overload(
        column: &ZoneColumn,
        mass: &[f64],
        limits: ZoneLimits<'_>,
        sites: Option<&ZoneSites>,
    ) -> f64 {
        let used = column.used(limits.loads, mass, limits.k);
        let overload = limits
            .cap_of(column.zone)
            .iter()
            .zip(used)
            .filter(|&(&cap, _)| cap > 0.0)
            .map(|(cap, used)| used / cap - 1.0)
            .fold(0.0, f64::max);
        match sites {
            Some(ZoneSites { prices, taken })
                if prices.price[column.zone] > prices.floor && prices.cap[column.zone] > 0.0 =>
            {
                let taken: f64 = taken.iter().map(|&(at, w)| mass[at] * w).sum();
                overload.max(taken / prices.cap[column.zone] - 1.0)
            }
            _ => overload,
        }
    }

    /// One exact dual ascent step per zone, first for each resource and then for the sites.
    fn ascend(
        &self,
        mass: &mut Mass,
        limits: ZoneLimits<'_>,
        duals: (&[f64], Option<&SitePrice>),
        root_zone: &[u32],
    ) -> StripStep {
        let ZoneLimits { loads, k, .. } = limits;
        let (v, prices) = duals;
        let Mass { log, linear } = mass;
        linear.clear();
        linear.extend(
            log.iter()
                .zip(&self.cells)
                .map(|(m, cells)| cells * m.exp()),
        );
        let sites: Vec<Option<ZoneSites>> = self
            .zones
            .iter()
            .map(|column| prices.map(|prices| self.sites_in(column, prices, root_zone)))
            .collect();
        let overload = self
            .zones
            .iter()
            .zip(&sites)
            .map(|(column, sites)| Self::overload(column, linear, limits, sites.as_ref()))
            .fold(0.0, f64::max);
        let ascend = |(column, sites): (&ZoneColumn, &Option<ZoneSites>)| {
            let cap = limits.cap_of(column.zone);
            let mut vz = Units::default();
            vz[..k].copy_from_slice(&v[column.zone * k..(column.zone + 1) * k]);
            for r in 0..k {
                let terms = || column.terms(loads, linear, r);
                let load: f64 = terms().map(|(unit, mass)| unit * mass).sum();
                if load <= 0.0 || (load <= cap[r] && vz[r] == 0.0) {
                    continue;
                }
                let step = if terms().all(|(unit, _)| unit == 0.0 || is_one_unit(unit)) {
                    (cap[r] / load).ln()
                } else {
                    let taken = column.loads.iter().map(|&(at, load)| {
                        let at = at as usize;
                        (loads.load(load).units[r], log[at] + self.cells[at].ln())
                    });
                    dual_step(|| taken.clone().filter(|&(unit, _)| unit > 0.0), cap[r])
                };
                let next = (vz[r] + step).min(0.0);
                let step = next - vz[r];
                let single = step.exp();
                for &(at, load) in &column.loads {
                    let unit = loads.load(load).units[r];
                    if unit > 0.0 {
                        let at = at as usize;
                        log[at] += unit * step;
                        if is_one_unit(unit) {
                            linear[at] *= single;
                        } else {
                            linear[at] = self.cells[at] * log[at].exp();
                        }
                    }
                }
                vz[r] = next;
            }
            let site_price = sites.as_ref().map_or(0.0, |sites| {
                self.ascend_sites(sites, column.zone, log, linear)
            });
            ZoneDuals { v: vz, site_price }
        };
        let duals = self.zones.iter().zip(&sites).map(ascend).collect();
        StripStep { overload, duals }
    }

    /// Moves the site price of `zone` and the mass with it. A zone without sites has no price.
    fn ascend_sites(
        &self,
        sites: &ZoneSites,
        zone: usize,
        log: &mut [f64],
        linear: &mut [f64],
    ) -> f64 {
        let ZoneSites { prices, taken } = sites;
        let cap = prices.cap[zone];
        if cap <= 0.0 {
            return 0.0;
        }
        let terms: Vec<(f64, f64)> = taken
            .iter()
            .map(|&(at, weight)| (log[at] + self.cells[at].ln(), weight))
            .collect();
        let now = prices.price[zone];
        let next = prices.balance(&terms, cap, now);
        for &(at, weight) in taken {
            let step = weight * (next - now);
            log[at] += step;
            linear[at] *= step.exp();
        }
        next
    }
}

/// Project `exp(logits)` onto rows summing to 1 and per-resource zone load at most `cap`,
/// by block dual ascent (Dykstra's form for KL). Ends on a row step, so rows are exact.
/// Writes `p` only when the overload falls within `cfg.tolerance` inside `cfg.max_sweeps` sweeps.
pub(super) fn sinkhorn(
    support: &Support,
    limits: ZoneLimits<'_>,
    logits: &[f64],
    duals: &mut Duals,
    cfg: &SinkhornCfg,
    p: &mut [f64],
) -> SinkhornOutcome {
    let ZoneLimits { loads, cap, k } = limits;
    assert_eq!(logits.len(), support.entries());
    assert_eq!(p.len(), support.entries());
    assert_eq!(cap.len(), duals.v.len());
    let strip_logits: Vec<Vec<f64>> = support
        .strips
        .par_iter()
        .map(|strip| strip.entries.iter().map(|&e| logits[e]).collect())
        .collect();
    let mut last_overload = f64::INFINITY;
    for sweep in 1..=cfg.max_sweeps {
        let v = &duals.v;
        let sites = duals.sites.as_ref();
        let site_shift =
            |e: usize| sites.map_or(0.0, |s| s.weight[e] * s.price[support.zone[e] as usize]);
        duals
            .u
            .par_iter_mut()
            .enumerate()
            .for_each_init(Vec::new, |shifted, (i, u)| {
                shifted.clear();
                let range = support.row(i);
                shifted.extend(range.map(|e| {
                    logits[e] + shift(v, k, support.entry_loads[e].of(loads)) + site_shift(e)
                }));
                let peak = shifted.iter().copied().fold(f64::NEG_INFINITY, f64::max);
                let sum: f64 = shifted.iter().map(|&x| (x - peak).exp()).sum();
                *u = -(peak + sum.ln());
            });
        let u = &duals.u;
        let log_mass = |e: usize, logit: f64, row: u32, span: LoadSpan| {
            logit + u[row as usize] + shift(v, k, span.of(loads)) + site_shift(e)
        };
        let steps: Vec<StripStep> = support
            .strips
            .par_iter()
            .zip(&strip_logits)
            .map_init(Mass::default, |mass, (strip, logits)| {
                let of = strip.entries.iter().zip(logits);
                let of = of.zip(&strip.rows).zip(&strip.loads);
                mass.log.clear();
                mass.log
                    .extend(of.map(|(((&e, &logit), &row), &span)| log_mass(e, logit, row, span)));
                strip.ascend(mass, limits, (v, sites), &support.zone)
            })
            .collect();
        let overload = steps.iter().map(|step| step.overload).fold(0.0, f64::max);
        last_overload = overload;
        if overload <= cfg.tolerance {
            p.par_iter_mut().enumerate().for_each(|(e, pe)| {
                let (row, span) = (support.entry_row[e], support.entry_loads[e]);
                *pe = log_mass(e, logits[e], row, span).exp();
            });
            return SinkhornOutcome::Converged {
                sweeps: sweep,
                overload,
            };
        }
        for (strip, step) in support.strips.iter().zip(&steps) {
            for (column, of_zone) in strip.zones.iter().zip(&step.duals) {
                let zone = column.zone;
                duals.v[zone * k..(zone + 1) * k].copy_from_slice(&of_zone.v[..k]);
                if let Some(sites) = duals.sites.as_mut() {
                    sites.price[zone] = of_zone.site_price;
                }
            }
        }
    }
    SinkhornOutcome::Exhausted {
        overload: last_overload,
    }
}

#[cfg(test)]
mod tests {
    use super::super::zones::Footprint;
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
    fn site_load_meets_capacity_unless_the_price_is_capped(
        #[case] cap_price: f64,
        #[case] start_price: f64,
        #[case] overloaded: bool,
    ) {
        let (rows, zones, sites) = (40, 5, 5.0);
        let mut seed = 7_u64;
        let mut demand = RowDemand::default();
        for _ in 0..rows {
            let mut one = Footprint::default();
            one.add(0, 0);
            demand.push(one);
        }
        let loads = ZoneLoads::new(1, zones, |_, zone| {
            let mut units = Units::default();
            units[0] = 1.0;
            vec![Load { zone, units }]
        });
        let every_zone: Vec<u32> = (0..zones as u32).collect();
        let support = Support::new(&vec![every_zone; rows], &demand, &loads, zones).unwrap();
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
        duals.sites = Some(SitePrice {
            weight: weight.clone(),
            cap: vec![sites; zones],
            floor: -cap_price,
            price: vec![start_price; zones],
        });
        let cfg = SinkhornCfg {
            max_sweeps: 20_000,
            tolerance: 1e-3,
        };
        let mut p = vec![0.0; support.entries()];
        let cap = vec![rows as f64; zones];
        let limits = ZoneLimits {
            loads: &loads,
            cap: &cap,
            k: 1,
        };
        let outcome = sinkhorn(&support, limits, &logits, &mut duals, &cfg, &mut p);
        assert!(matches!(outcome, SinkhornOutcome::Converged { .. }));
        for i in 0..rows {
            let sum: f64 = support.row(i).map(|e| p[e]).sum();
            assert!((sum - 1.0).abs() < 1e-9, "row {i} sums to {sum}");
        }
        let mut load = vec![0.0; zones];
        for (e, &z) in support.zone.iter().enumerate() {
            load[z as usize] += p[e] * weight[e];
        }
        let limit = sites * (1.0 + cfg.tolerance);
        assert_eq!(load.iter().any(|&l| l > limit), overloaded, "{load:?}");
    }

    /// What every third row demands on top of one unit of its own resource.
    #[derive(Clone, Copy, PartialEq)]
    enum Extra {
        OneOfNext,
        /// Three more units of its own resource.
        Stack,
        /// Two units of its own resource in the next zone.
        Tall,
    }

    impl Extra {
        fn loads(self, row: usize, k: usize, zone: u32) -> Vec<Load> {
            let own = row % k;
            let mut here = Load {
                zone,
                units: Units::default(),
            };
            here.units[own] = 1.0;
            let extra = row.is_multiple_of(3).then_some(self);
            match extra {
                Some(Self::OneOfNext) if k > 1 => here.units[(row + 1) % k] = 1.0,
                Some(Self::Stack) => here.units[own] = 4.0,
                Some(Self::Tall) => {
                    let mut above = Load {
                        zone: zone + 1,
                        units: Units::default(),
                    };
                    above.units[own] = 2.0;
                    return vec![here, above];
                }
                _ => {}
            }
            vec![here]
        }
    }

    #[rstest]
    #[case::dense_one_resource(40, 6, 1, 1.5, 1.0, None, Extra::OneOfNext)]
    #[case::dense_two_resources(60, 9, 2, 1.2, 5.0, None, Extra::OneOfNext)]
    #[case::banded_tight(80, 16, 2, 1.05, 20.0, Some(4), Extra::OneOfNext)]
    #[case::banded_sharp(50, 25, 3, 2.0, 200.0, Some(6), Extra::OneOfNext)]
    #[case::stacked(60, 9, 2, 1.2, 5.0, None, Extra::Stack)]
    #[case::stacked_sharp(60, 9, 2, 1.2, 200.0, None, Extra::Stack)]
    #[case::tall(60, 9, 2, 1.3, 5.0, None, Extra::Tall)]
    #[case::tall_sharp(60, 9, 2, 1.3, 200.0, None, Extra::Tall)]
    fn rows_sum_to_one_and_zones_stay_within_capacity(
        #[case] rows: usize,
        #[case] zones: usize,
        #[case] k: usize,
        #[case] slack: f64,
        #[case] beta: f64,
        #[case] band: Option<usize>,
        #[case] extra: Extra,
    ) {
        let mut seed = 0x5eed_u64 ^ (rows * zones * k) as u64;
        let mut demand = RowDemand::default();
        for i in 0..rows {
            let mut footprint = Footprint::default();
            footprint.add(i as i32, 0);
            demand.push(footprint);
        }
        let loads = ZoneLoads::new(rows, zones, |row, zone| extra.loads(row, k, zone));
        let roots = zones - usize::from(extra == Extra::Tall);
        let support_rows: Vec<Vec<u32>> = (0..rows)
            .map(|i| match band {
                None => (0..roots as u32).collect(),
                Some(w) => {
                    let start = (i * zones / rows).min(zones - w);
                    (start as u32..(start + w) as u32).collect()
                }
            })
            .collect();
        let mut cap = vec![0.0; zones * k];
        for r in 0..k {
            let of_row = |i| -> f64 { loads.of(i, 0).iter().map(|load| load.units[r]).sum() };
            let total: f64 = (0..rows).map(of_row).sum();
            for z in 0..zones {
                cap[z * k + r] = (slack * total / zones as f64).ceil();
            }
        }
        let support = Support::new(&support_rows, &demand, &loads, 1).unwrap();
        let logits: Vec<f64> = (0..support.entries())
            .map(|_| -beta * lcg(&mut seed))
            .collect();
        let mut duals = Duals::zero(rows, zones, k);
        let cfg = SinkhornCfg {
            max_sweeps: 20_000,
            tolerance: 1e-3,
        };
        let limits = ZoneLimits {
            loads: &loads,
            cap: &cap,
            k,
        };
        let mut p = vec![0.0; support.entries()];
        let outcome = sinkhorn(&support, limits, &logits, &mut duals, &cfg, &mut p);
        assert!(
            matches!(outcome, SinkhornOutcome::Converged { .. }),
            "Sinkhorn did not converge"
        );
        for i in 0..rows {
            let sum: f64 = support.row(i).map(|e| p[e]).sum();
            assert!((sum - 1.0).abs() < 1e-9, "row {i} sums to {sum}");
        }
        let mut used = vec![0.0; cap.len()];
        for (e, mass) in p.iter().enumerate() {
            for load in support.entry_loads[e].of(&loads) {
                for r in 0..k {
                    used[load.zone as usize * k + r] += mass * load.units[r];
                }
            }
        }
        for (at, (used, cap)) in used.iter().zip(&cap).enumerate() {
            assert!(
                *used <= cap * (1.0 + cfg.tolerance) + 1e-12,
                "zone {} resource {} load {used} over capacity {cap}",
                at / k,
                at % k
            );
        }
    }

    #[rstest]
    #[case::flat(&[(1.0, 0.7), (1.0, 0.0)], 1.5)]
    #[case::mixed(&[(1.0, 0.7), (4.0, 0.0), (0.25, 1.1)], 0.5)]
    #[case::room_to_grow(&[(1.0, -2.3), (4.0, -4.6)], 8.0)]
    #[case::far(&[(1.0, 0.0), (8.0, 14.0)], 1e-3)]
    #[case::far_below_with_a_stack(&[(1.0, -100.0), (8.0, -110.0)], 16.0)]
    #[case::beyond_the_exponent_range(&[(1.0, -700.0), (2.0, -900.0)], 16.0)]
    fn a_dual_step_meets_the_capacity(#[case] terms: &[(f64, f64)], #[case] cap: f64) {
        let step = dual_step(|| terms.iter().copied(), cap);
        let load: f64 = terms.iter().map(|(u, m)| u * (m + u * step).exp()).sum();
        assert!((load / cap - 1.0).abs() < 1e-9, "load {load}, not {cap}");
    }
}
