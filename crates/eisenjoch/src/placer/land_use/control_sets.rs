use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::context::{Context, XILINX_UARCH};
use crate::netlist::CellId;
use crate::placer::{PlacerError, SiteResource};

use super::algorithm::Assignment;
use super::config::SliceGrouping;
use super::failed;
use super::interaction::Interaction;
use super::sinkhorn::{SlicePrice, Support};
use super::zones::{Resources, RowDemand, ZoneLevel};

const XC7_FF_BUCKET: &str = "SLICE_FFX";

/// X inputs per flip-flop BEL of an xc7 slice: AX to DX serve its eight flip-flops.
const X_INPUTS_PER_FF: f64 = 0.5;

fn cluster_children(ctx: &Context, root: CellId) -> Vec<CellId> {
    ctx.design
        .clusters
        .get(&root)
        .map_or_default(|cluster| cluster.constr_children.clone())
}

/// The flip-flops one slice takes, and how many of them can be lone, each with an X input.
#[derive(Clone, Copy)]
struct SliceShape {
    ffs: f64,
    lone_ffs: f64,
    ff_resource: usize,
}

impl SliceShape {
    fn capacity(&self, level: &ZoneLevel) -> Vec<f64> {
        (0..level.zones())
            .map(|z| level.cap[z * level.k + self.ff_resource] / self.ffs)
            .collect()
    }
}

/// The flip-flop of a row. A lone one is outside any cluster.
#[derive(Clone, Copy)]
struct RowFf {
    set: u32,
    is_lone: bool,
}

/// The flip-flop control sets: flip-flops share a slice only when their control pins carry the same nets.
pub(super) struct ControlSets {
    shape: SliceShape,
    of_row: Vec<Option<RowFf>>,
    count: usize,
    grouping: SliceGrouping,
}

impl ControlSets {
    /// None when no row takes a flip-flop.
    pub(super) fn build(
        ctx: &Context,
        rows: &[CellId],
        resources: &Resources,
        grouping: SliceGrouping,
    ) -> Result<Option<Self>, PlacerError> {
        let unsupported = |why: String| {
            failed(format!(
                "land_use cannot group flip-flops into slices: {why}. Unset `slice_grouping`."
            ))
        };
        let chipdb = ctx.chipdb();
        if chipdb.uarch() != XILINX_UARCH {
            return Err(unsupported(format!(
                "the {} architecture has no slices",
                chipdb.uarch()
            )));
        }
        let ff = ctx.id(XC7_FF_BUCKET);
        let ff_bels = ctx.bucket_bel_list(ff);
        let sample = *ff_bels
            .first()
            .ok_or_else(|| unsupported(format!("the chip has no {XC7_FF_BUCKET} BEL")))?;
        let tile_type = chipdb.tile_type_index(sample.tile());
        let bels = chipdb.tile_type_by_index(tile_type).bels.get();
        let is_ff =
            |bel: i32| chipdb.constid_str(bels[bel as usize].bel_type()) == Some(XC7_FF_BUCKET);
        let mut control_pins = Vec::new();
        let mut sharing_ffs = Vec::new();
        for (_, sharers) in chipdb.shared_wires_in_tile_type(tile_type) {
            let own = sharers.iter().find(|&&(bel, _)| bel == sample.index());
            if let Some(&(_, pin)) = own.filter(|_| sharers.iter().all(|&(bel, _)| is_ff(bel))) {
                let name = chipdb
                    .constid_str(pin)
                    .ok_or_else(|| unsupported(format!("BEL pin {pin} has no name")))?;
                control_pins.push(ctx.id(name));
                sharing_ffs.push(sharers.len());
            }
        }
        let ffs = match sharing_ffs.as_slice() {
            [first, rest @ ..] if rest.iter().all(|n| n == first) => *first as f64,
            _ => {
                return Err(unsupported(format!(
                    "its control pins serve {sharing_ffs:?} flip-flops instead of one whole slice"
                )))
            }
        };
        let ff_bucket = SiteResource::Bucket(ff);
        let Some(ff_resource) = resources.items.iter().position(|&item| item == ff_bucket) else {
            return Ok(None);
        };
        let mut index = FxHashMap::default();
        let is_ff = |&c: &CellId| ctx.resolve_bucket(ctx.design.cell(c).cell_type) == ff;
        let of_row = rows
            .iter()
            .map(|&root| {
                let children = cluster_children(ctx, root);
                let is_lone = children.is_empty();
                let members = std::iter::once(root).chain(children);
                let ffs: Vec<CellId> = members.filter(is_ff).collect();
                let c = match ffs.as_slice() {
                    [] => return Ok(None),
                    &[c] if ctx.cluster_offset(c).y == 0 => c,
                    _ => {
                        return Err(unsupported(format!(
                            "the cluster of {} has several flip-flops, or one outside the tile of its root",
                            ctx.name_of(ctx.design.cell(root).name)
                        )))
                    }
                };
                let nets: Vec<_> = control_pins
                    .iter()
                    .map(|&pin| ctx.design.cell(c).port_net(pin))
                    .collect();
                let next = index.len() as u32;
                let set = *index.entry(nets).or_insert(next);
                Ok(Some(RowFf { set, is_lone }))
            })
            .collect::<Result<_, PlacerError>>()?;
        Ok(Some(Self {
            shape: SliceShape {
                ffs,
                lone_ffs: ffs * X_INPUTS_PER_FF,
                ff_resource,
            },
            of_row,
            count: index.len(),
            grouping,
        }))
    }

    fn is_lone(&self, row: usize) -> bool {
        self.of_row[row].is_some_and(|ff| ff.is_lone)
    }

    /// Whether the slices over capacity exceed `tolerance` of those needed, with each row in its peak zone.
    pub(super) fn short_of_slices(&self, asg: &Assignment, tolerance: f64) -> bool {
        #[derive(Default)]
        struct Count {
            ffs: f64,
            lone_ffs: f64,
        }
        let support = &asg.support;
        let mut counts: FxHashMap<(u32, u32), Count> = FxHashMap::default();
        for i in 0..support.rows() {
            if let Some(RowFf { set, is_lone }) = self.of_row[i] {
                let count = counts
                    .entry((support.zone[asg.best_entry(i)], set))
                    .or_default();
                count.ffs += support.mass[i];
                if is_lone {
                    count.lone_ffs += support.mass[i];
                }
            }
        }
        let mut need = vec![0.0; asg.level.zones()];
        for (&(z, _), count) in &counts {
            need[z as usize] += (count.ffs / self.shape.ffs)
                .ceil()
                .max((count.lone_ffs / self.shape.lone_ffs).ceil());
        }
        let over: f64 = need
            .iter()
            .zip(self.shape.capacity(&asg.level))
            .map(|(n, c)| (n - c).max(0.0))
            .sum();
        let need: f64 = need.iter().sum();
        log::info!(
            "[land_use] slices: {} control sets need {need:.0}, {over:.0} over capacity",
            self.count
        );
        over > tolerance * need
    }

    /// The lone flip-flops of each control set in slice-sized groups, by bisection of their mean positions.
    fn groups(&self, positions: &[[f64; 2]]) -> Vec<Vec<usize>> {
        let mut of_set: Vec<Vec<usize>> = vec![Vec::new(); self.count];
        for (i, ff) in self.of_row.iter().enumerate() {
            if let Some(ff) = ff.filter(|ff| ff.is_lone) {
                of_set[ff.set as usize].push(i);
            }
        }
        let size = self.shape.lone_ffs as usize;
        let mut pending: Vec<Vec<usize>> = of_set.into_iter().filter(|m| !m.is_empty()).collect();
        let mut groups = Vec::new();
        while let Some(mut members) = pending.pop() {
            if members.len() <= size {
                groups.push(members);
                continue;
            }
            let extent = |axis: usize| {
                let along = members.iter().map(|&i| positions[i][axis]);
                along.clone().fold(f64::NEG_INFINITY, f64::max)
                    - along.fold(f64::INFINITY, f64::min)
            };
            let axis = usize::from(extent(1) > extent(0));
            members.sort_by(|&i, &j| {
                positions[i][axis]
                    .total_cmp(&positions[j][axis])
                    .then(i.cmp(&j))
            });
            let rest = members.split_off(members.len().div_ceil(size) / 2 * size);
            pending.push(members);
            pending.push(rest);
        }
        groups
    }

    /// The same problem with each group of lone flip-flops contracted to one row on every zone that hosts it.
    pub(super) fn contract(
        self,
        asg: Assignment,
        demand: &RowDemand,
        inter: &Interaction,
    ) -> Result<(Assignment, Interaction, SliceGroups), PlacerError> {
        let mut members = self.groups(&asg.mean_positions());
        let groups = members.len();
        members.extend(
            (0..asg.support.rows())
                .filter(|&i| !self.is_lone(i))
                .map(|i| vec![i]),
        );
        let mut merged_row = vec![0; asg.support.rows()];
        for (r, rows) in members.iter().enumerate() {
            for &i in rows {
                merged_row[i] = r as u32;
            }
        }
        let lead = || members.iter().map(|rows| rows[0]);
        let (zones, p): (Vec<_>, Vec<_>) = members
            .iter()
            .map(|rows| mean_on_all_hosts(&asg, demand, rows))
            .unzip();
        let demand = demand.select(lead());
        let support = Support::weighted(
            &zones,
            &demand,
            members.iter().map(|rows| rows.len() as f64).collect(),
            &asg.loads,
            asg.level.nx,
        )?;
        let sets = Self {
            of_row: lead().map(|i| self.of_row[i]).collect(),
            ..self
        };
        let slices = SliceGroups {
            sets,
            demand,
            merged_row,
        };
        let merged = slices.merge(inter)?;
        log::info!(
            "[land_use] grouped {} flip-flops into {groups} slices, {} rows left, nnz(A)={}",
            asg.support.rows() - (members.len() - groups),
            members.len(),
            merged.a.compute_nnz()
        );
        let asg = Assignment {
            level: asg.level,
            loads: asg.loads,
            support,
            p: p.into_iter().flatten().collect(),
        };
        Ok((asg, merged, slices))
    }
}

/// The mean assignment of `rows` over every zone that hosts the first of them.
fn mean_on_all_hosts(asg: &Assignment, demand: &RowDemand, rows: &[usize]) -> (Vec<u32>, Vec<f64>) {
    let footprint = demand.footprint_of(rows[0]);
    let hosts: Vec<u32> = (0..asg.level.zones() as u32)
        .filter(|&z| !asg.loads.of(footprint, z).is_empty())
        .collect();
    let mut p = vec![0.0; hosts.len()];
    for e in rows.iter().flat_map(|&i| asg.support.row(i)) {
        let host = hosts
            .binary_search(&asg.support.zone[e])
            .expect("a row occupies only zones that host it");
        p[host] += asg.p[e];
    }
    for q in &mut p {
        *q /= rows.len() as f64;
    }
    (hosts, p)
}

/// Contracted rows: a lone row is a group that fills one slice, and the others are single clusters.
pub(super) struct SliceGroups {
    sets: ControlSets,
    pub demand: RowDemand,
    merged_row: Vec<u32>,
}

impl SliceGroups {
    pub(super) fn merge(&self, inter: &Interaction) -> Result<Interaction, PlacerError> {
        inter.merged(&self.merged_row, self.sets.of_row.len())
    }

    pub(super) fn free_slices(&self, level: &ZoneLevel) -> SlicePrice {
        SlicePrice {
            weight: Vec::new(),
            cap: self.sets.shape.capacity(level),
            floor: 0.0,
            price: vec![0.0; level.zones()],
        }
    }

    pub(super) fn price_floor(&self, gamma: f64) -> f64 {
        -self.sets.grouping.price_cap * gamma
    }

    /// Slices per flip-flop of each entry: a full slice shares one, and a flip-flop alone in its zone takes one.
    pub(super) fn weights(&self, asg: &Assignment) -> Vec<f64> {
        let support = &asg.support;
        let ff_of = |e: usize| self.sets.of_row[support.entry_row[e] as usize];
        let mut occupancy: FxHashMap<(u32, u32), f64> = FxHashMap::default();
        for e in 0..support.entries() {
            if let Some(RowFf { set, .. }) = ff_of(e) {
                *occupancy.entry((support.zone[e], set)).or_default() +=
                    support.entry_mass(e) * asg.p[e];
            }
        }
        (0..support.entries())
            .into_par_iter()
            .map(|e| match ff_of(e) {
                None => 0.0,
                Some(RowFf { is_lone: true, .. }) => 1.0 / support.entry_mass(e),
                Some(RowFf { set, .. }) => {
                    1.0 / occupancy[&(support.zone[e], set)].clamp(1.0, self.sets.shape.ffs)
                }
            })
            .collect()
    }

    /// One zone per original row within every capacity. Rows choose in order of certainty and take their
    /// likeliest zone with room, or else the nearest one.
    pub(super) fn round(
        &self,
        asg: &Assignment,
        (cost_x, cost_y): (f64, f64),
    ) -> Result<Vec<u32>, PlacerError> {
        let rows = asg.support.rows();
        let certainty: Vec<f64> = (0..rows).map(|i| asg.p[asg.best_entry(i)]).collect();
        let mut order: Vec<usize> = (0..rows).collect();
        order.sort_by(|&a, &b| certainty[b].total_cmp(&certainty[a]).then(a.cmp(&b)));
        let mut vacancy = Vacancy::new(self, asg);
        let mut zone = vec![0; rows];
        let mut off_peak = 0usize;
        let mut off_support = 0usize;
        let mut farthest = 0.0_f64;
        for i in order {
            let mut choices: Vec<usize> = asg.support.row(i).collect();
            choices.sort_by(|&a, &b| asg.p[b].total_cmp(&asg.p[a]).then(a.cmp(&b)));
            let peak = asg.support.zone[choices[0]];
            let (peak_x, peak_y) = asg.level.centre(peak);
            let distance = |z: u32| {
                let (x, y) = asg.level.centre(z);
                cost_x * (x - peak_x).abs() + cost_y * (y - peak_y).abs()
            };
            let likeliest = choices
                .iter()
                .map(|&e| asg.support.zone[e])
                .find(|&z| vacancy.fits(i, z));
            let taken = if let Some(z) = likeliest {
                z
            } else {
                let nearest = (0..asg.level.zones() as u32)
                        .filter(|&z| vacancy.fits(i, z))
                        .min_by(|&a, &b| distance(a).total_cmp(&distance(b)))
                        .ok_or_else(|| {
                            failed(format!(
                                "land_use rounding: no zone has room for row {i} of {rows}. Unset `slice_grouping` to leave it to the legaliser."
                            ))
                        })?;
                off_support += 1;
                farthest = farthest.max(distance(nearest));
                nearest
            };
            off_peak += usize::from(taken != peak);
            vacancy.take(i, taken);
            zone[i] = taken;
        }
        log::info!(
            "[land_use] rounding: {off_peak} of {rows} rows left their peak zone, {off_support} left their support, farthest {farthest:.1}"
        );
        Ok(self.merged_row.iter().map(|&r| zone[r as usize]).collect())
    }
}

/// The groups and clustered flip-flops of one control set in one zone.
#[derive(Clone, Copy, Default)]
struct SliceUse {
    groups: f64,
    clustered: f64,
}

impl SliceUse {
    fn slices(self, shape: &SliceShape) -> f64 {
        let ffs = self.groups * shape.lone_ffs + self.clustered;
        self.groups.max((ffs / shape.ffs).ceil())
    }
}

/// The room left in each zone while the rows take their zones one by one.
struct Vacancy<'a> {
    sets: &'a ControlSets,
    demand: &'a RowDemand,
    asg: &'a Assignment,
    free: Vec<f64>,
    free_slices: Vec<f64>,
    used: FxHashMap<(u32, u32), SliceUse>,
}

impl<'a> Vacancy<'a> {
    fn new(groups: &'a SliceGroups, asg: &'a Assignment) -> Self {
        let SliceGroups { sets, demand, .. } = groups;
        Self {
            sets,
            demand,
            asg,
            free: asg.level.cap.clone(),
            free_slices: sets.shape.capacity(&asg.level),
            used: FxHashMap::default(),
        }
    }

    /// The use of the set of `ff` in zone `z` once `row` joins it, and the slices that adds.
    fn joined(&self, row: usize, ff: RowFf, z: u32) -> (SliceUse, f64) {
        let now = self.used.get(&(z, ff.set)).copied().unwrap_or_default();
        let mut next = now;
        if ff.is_lone {
            next.groups += 1.0;
        } else {
            next.clustered += self.asg.support.mass[row];
        }
        let shape = &self.sets.shape;
        (next, next.slices(shape) - now.slices(shape))
    }

    /// The index in `free` and the units of each resource that `row` takes with its root in `z`.
    fn taken(&self, row: usize, z: u32) -> Vec<(usize, f64)> {
        let k = self.asg.level.k;
        let cells = self.asg.support.mass[row];
        let loads = self.asg.loads.of(self.demand.footprint_of(row), z).iter();
        loads
            .flat_map(|load| {
                let units = load.units[..k].iter().enumerate();
                let units = units.filter(|&(_, &units)| units > 0.0);
                units.map(|(r, units)| (load.zone as usize * k + r, units * cells))
            })
            .collect()
    }

    fn fits(&self, row: usize, z: u32) -> bool {
        let taken = self.taken(row, z);
        !taken.is_empty()
            && taken.iter().all(|&(slot, units)| self.free[slot] >= units)
            && self.sets.of_row[row].is_none_or(|ff| {
                let (_, added) = self.joined(row, ff, z);
                added <= 0.0 || self.free_slices[z as usize] >= added
            })
    }

    fn take(&mut self, row: usize, z: u32) {
        for (slot, units) in self.taken(row, z) {
            self.free[slot] -= units;
        }
        if let Some(ff) = self.sets.of_row[row] {
            let (next, added) = self.joined(row, ff, z);
            self.used.insert((z, ff.set), next);
            self.free_slices[z as usize] -= added;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::zones::{Footprint, TileCapacity};
    use super::*;
    use rstest::rstest;

    const FF: usize = 0;
    const LUT: usize = 1;

    fn control_sets(sets: &[u32], is_lone: bool, count: usize) -> ControlSets {
        let of_row = sets.iter().map(|&set| Some(RowFf { set, is_lone }));
        ControlSets {
            shape: SliceShape {
                ffs: 8.0,
                lone_ffs: 4.0,
                ff_resource: FF,
            },
            of_row: of_row.collect(),
            count,
            grouping: SliceGrouping::new(100.0),
        }
    }

    #[test]
    fn groups_hold_neighbours_of_one_control_set() {
        let sets: Vec<u32> = (0..12).map(|i| i % 2).collect();
        let positions: Vec<[f64; 2]> = (0..12).map(|i| [f64::from(i), 0.0]).collect();
        let mut groups = control_sets(&sets, true, 2).groups(&positions);
        groups.sort_unstable();
        assert_eq!(
            groups,
            [vec![0, 2, 4, 6], vec![1, 3, 5, 7], vec![8, 10], vec![9, 11]]
        );
    }

    #[rstest]
    #[case::one_control_set_shares_the_slice([0, 0], [0, 0])]
    #[case::two_control_sets_need_two_slices([0, 1], [0, 1])]
    fn rounding_keeps_every_zone_within_its_slices(#[case] set: [u32; 2], #[case] zones: [u32; 2]) {
        let tiles = TileCapacity {
            width: 2,
            height: 1,
            k: 2,
            cap: vec![8.0; 4],
        };
        let mut demand = RowDemand::default();
        for _ in 0..2 {
            let mut pair = Footprint::default();
            pair.add(0, FF, 1.0);
            pair.add(0, LUT, 1.0);
            demand.push(pair);
        }
        let level = ZoneLevel::build(&tiles, 1, 1);
        let loads = level.loads(&tiles, &demand);
        let asg = Assignment {
            support: Support::new(&vec![vec![0, 1]; 2], &demand, &loads, level.nx).unwrap(),
            level,
            loads,
            p: vec![0.9, 0.1, 0.8, 0.2],
        };
        let slices = SliceGroups {
            sets: control_sets(&set, false, 2),
            demand,
            merged_row: vec![0, 1],
        };
        assert_eq!(slices.round(&asg, (1.0, 1.0)).unwrap(), zones);
    }
}
