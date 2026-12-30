use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::context::{Context, XILINX_UARCH};
use crate::netlist::CellId;
use crate::placer::PlacerError;

use super::algorithm::{cluster_children, failed, Assignment, XC7_FF_BUCKET};
use super::config::SliceGrouping;
use super::interaction::{Interaction, RowMerge};
use super::sinkhorn::{SlicePrice, Support};
use super::zones::{Demand, Resource, Resources, ZoneLevel, X_INPUTS_PER_FF};

/// The flip-flops one slice takes. A lone flip-flop, one outside any cluster, also takes an X input.
#[derive(Clone, Copy)]
struct SliceShape {
    ffs: f64,
    lone_ffs: f64,
    ff_resource: usize,
    lone_demand: Demand,
}

impl SliceShape {
    fn capacity(&self, level: &ZoneLevel) -> Vec<f64> {
        (0..level.zones())
            .map(|z| level.cap[z * level.k + self.ff_resource] / self.ffs)
            .collect()
    }
}

/// The flip-flop control sets: flip-flops share a slice only when their control pins carry the same nets.
pub(super) struct ControlSets {
    shape: SliceShape,
    of_row: Vec<Option<u32>>,
    count: usize,
    grouping: SliceGrouping,
}

impl ControlSets {
    pub fn build(
        ctx: &Context,
        rows: &[CellId],
        resources: &mut Resources,
        grouping: SliceGrouping,
    ) -> Result<Self, PlacerError> {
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
        let mut index = FxHashMap::default();
        let of_row = rows
            .iter()
            .map(|&root| {
                std::iter::once(root)
                    .chain(cluster_children(ctx, root))
                    .find(|&c| ctx.resolve_bucket(ctx.design.cell(c).cell_type) == ff)
                    .map(|c| {
                        let nets: Vec<_> = control_pins
                            .iter()
                            .map(|&pin| ctx.design.cell(c).port_net(pin))
                            .collect();
                        let next = index.len() as u32;
                        *index.entry(nets).or_insert(next)
                    })
            })
            .collect();
        let ff_resource = resources.index_of(Resource::Bucket(ff))?;
        let mut lone_demand = Demand::default();
        for resource in [ff_resource, resources.index_of(Resource::XInput { ff })?] {
            lone_demand.add(resource).map_err(failed)?;
        }
        Ok(Self {
            shape: SliceShape {
                ffs,
                lone_ffs: ffs * X_INPUTS_PER_FF,
                ff_resource,
                lone_demand,
            },
            of_row,
            count: index.len(),
            grouping,
        })
    }

    fn is_lone(&self, support: &Support, row: usize) -> bool {
        self.of_row[row].is_some()
            && support.demand[row]
                .iter()
                .all(|r| self.shape.lone_demand.contains(r))
    }

    /// Whether the slices over capacity exceed `tolerance` of those needed, with each row in its peak zone.
    pub fn short_of_slices(&self, asg: &Assignment, tolerance: f64) -> bool {
        #[derive(Default)]
        struct Count {
            ffs: f64,
            lone_ffs: f64,
        }
        let support = &asg.support;
        let mut counts: FxHashMap<(u32, u32), Count> = FxHashMap::default();
        for i in 0..support.rows() {
            if let Some(set) = self.of_row[i] {
                let count = counts.entry((support.zone[asg.peak(i)], set)).or_default();
                count.ffs += support.mass[i];
                if self.is_lone(support, i) {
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
        eprintln!(
            "[land_use] slices: {} control sets need {need:.0}, {over:.0} over capacity",
            self.count
        );
        over > tolerance * need
    }

    /// The lone flip-flops of each control set in slice-sized groups, by bisection of their mean positions.
    fn groups(&self, support: &Support, positions: &[[f64; 2]]) -> Vec<Vec<usize>> {
        let mut of_set: Vec<Vec<usize>> = vec![Vec::new(); self.count];
        for (i, set) in self.of_row.iter().enumerate() {
            if let Some(set) = set.filter(|_| self.is_lone(support, i)) {
                of_set[set as usize].push(i);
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
    pub fn contract(
        self,
        asg: Assignment,
        inter: &Interaction,
    ) -> Result<(Assignment, Interaction, SliceGroups), PlacerError> {
        let mut members = self.groups(&asg.support, &asg.mean_positions());
        let groups = members.len();
        members.extend(
            (0..asg.support.rows())
                .filter(|&i| !self.is_lone(&asg.support, i))
                .map(|i| vec![i]),
        );
        let mut merged_row = vec![0; asg.support.rows()];
        for (r, rows) in members.iter().enumerate() {
            rows.iter().for_each(|&i| merged_row[i] = r as u32);
        }
        let lead = || members.iter().map(|rows| rows[0]);
        let (zones, p): (Vec<_>, Vec<_>) = members
            .iter()
            .map(|rows| mean_on_all_hosts(&asg, rows))
            .unzip();
        let support = Support::weighted(
            zones,
            lead().map(|i| asg.support.demand[i]).collect(),
            members.iter().map(|rows| rows.len() as f64).collect(),
            asg.level.zones(),
        )?;
        let sets = Self {
            of_row: lead().map(|i| self.of_row[i]).collect(),
            ..self
        };
        let slices = SliceGroups {
            sets,
            rows: RowMerge::new(merged_row, members.len(), inter.a.as_ref()),
        };
        let merged = slices.merge(inter);
        eprintln!(
            "[land_use] grouped {} flip-flops into {groups} slices, {} rows left, nnz(A)={}",
            asg.support.rows() - (members.len() - groups),
            members.len(),
            merged.a.compute_nnz()
        );
        let asg = Assignment {
            level: asg.level,
            support,
            p: p.into_iter().flatten().collect(),
        };
        Ok((asg, merged, slices))
    }
}

/// The mean assignment of `rows`, which share one demand, over every zone that hosts it.
fn mean_on_all_hosts(asg: &Assignment, rows: &[usize]) -> (Vec<u32>, Vec<f64>) {
    let demand = asg.support.demand[rows[0]];
    let hosts: Vec<u32> = (0..asg.level.zones() as u32)
        .filter(|&z| asg.level.hosts(z, demand))
        .collect();
    let mut p = vec![0.0; hosts.len()];
    for e in rows.iter().flat_map(|&i| asg.support.row(i)) {
        let host = hosts
            .binary_search(&asg.support.zone[e])
            .expect("a row occupies only zones that host it");
        p[host] += asg.p[e];
    }
    p.iter_mut().for_each(|q| *q /= rows.len() as f64);
    (hosts, p)
}

/// Contracted rows: a lone row is a group that fills one slice, and the others are single clusters.
pub(super) struct SliceGroups {
    sets: ControlSets,
    rows: RowMerge,
}

impl SliceGroups {
    pub fn merge(&self, inter: &Interaction) -> Interaction {
        self.rows.merge(inter)
    }

    /// The value of each original row, given one per merged row.
    pub fn by_original_row<T: Copy>(&self, merged: &[T]) -> Vec<T> {
        self.rows.row.iter().map(|&r| merged[r as usize]).collect()
    }

    pub fn free_slices(&self, level: &ZoneLevel) -> SlicePrice {
        SlicePrice {
            weight: Vec::new(),
            cap: self.sets.shape.capacity(level),
            floor: 0.0,
            price: vec![0.0; level.zones()],
        }
    }

    pub fn price_floor(&self, gamma: f64) -> f64 {
        -self.sets.grouping.price_cap * gamma
    }

    /// Slices per flip-flop of each entry: a full slice shares one, and a flip-flop alone in its zone takes one.
    pub fn weights(&self, asg: &Assignment) -> Vec<f64> {
        let support = &asg.support;
        let set_of = |e: usize| self.sets.of_row[support.entry_row[e] as usize];
        let mut occupancy: FxHashMap<(u32, u32), f64> = FxHashMap::default();
        for e in 0..support.entries() {
            if let Some(set) = set_of(e) {
                *occupancy.entry((support.zone[e], set)).or_default() +=
                    support.entry_mass(e) * asg.p[e];
            }
        }
        (0..support.entries())
            .into_par_iter()
            .map(|e| match set_of(e) {
                None => 0.0,
                Some(_) if self.sets.is_lone(support, support.entry_row[e] as usize) => {
                    1.0 / support.entry_mass(e)
                }
                Some(set) => {
                    1.0 / occupancy[&(support.zone[e], set)].clamp(1.0, self.sets.shape.ffs)
                }
            })
            .collect()
    }

    /// One zone per original row within every capacity. Rows choose in order of certainty and take their
    /// likeliest zone with room, or else the nearest one.
    pub fn round(
        &self,
        asg: &Assignment,
        (cost_x, cost_y): (f64, f64),
    ) -> Result<Vec<u32>, PlacerError> {
        let rows = asg.support.rows();
        let certainty: Vec<f64> = (0..rows).map(|i| asg.p[asg.peak(i)]).collect();
        let mut order: Vec<usize> = (0..rows).collect();
        order.sort_by(|&a, &b| certainty[b].total_cmp(&certainty[a]).then(a.cmp(&b)));
        let mut vacancy = Vacancy::new(&self.sets, asg);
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
            let taken = match likeliest {
                Some(z) => z,
                None => {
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
                }
            };
            off_peak += usize::from(taken != peak);
            vacancy.take(i, taken);
            zone[i] = taken;
        }
        eprintln!(
            "[land_use] rounding: {off_peak} of {rows} rows left their peak zone, {off_support} left their support, farthest {farthest:.1}"
        );
        Ok(self.by_original_row(&zone))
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
    asg: &'a Assignment,
    free: Vec<f64>,
    free_slices: Vec<f64>,
    used: FxHashMap<(u32, u32), SliceUse>,
}

impl<'a> Vacancy<'a> {
    fn new(sets: &'a ControlSets, asg: &'a Assignment) -> Self {
        Self {
            sets,
            asg,
            free: asg.level.cap.clone(),
            free_slices: sets.shape.capacity(&asg.level),
            used: FxHashMap::default(),
        }
    }

    /// The use of `set` in zone `z` once `row` joins it, and the slices that adds.
    fn joined(&self, row: usize, set: u32, z: u32) -> (SliceUse, f64) {
        let now = self.used.get(&(z, set)).copied().unwrap_or_default();
        let mut next = now;
        if self.sets.is_lone(&self.asg.support, row) {
            next.groups += 1.0;
        } else {
            next.clustered += self.asg.support.mass[row];
        }
        let shape = &self.sets.shape;
        (next, next.slices(shape) - now.slices(shape))
    }

    fn fits(&self, row: usize, z: u32) -> bool {
        let support = &self.asg.support;
        let slot = z as usize * self.asg.level.k;
        support.demand[row]
            .iter()
            .all(|r| self.free[slot + r] >= support.mass[row])
            && self.sets.of_row[row].is_none_or(|set| {
                let (_, added) = self.joined(row, set, z);
                added <= 0.0 || self.free_slices[z as usize] >= added
            })
    }

    fn take(&mut self, row: usize, z: u32) {
        let support = &self.asg.support;
        let slot = z as usize * self.asg.level.k;
        for r in support.demand[row].iter() {
            self.free[slot + r] -= support.mass[row];
        }
        if let Some(set) = self.sets.of_row[row] {
            let (next, added) = self.joined(row, set, z);
            self.used.insert((z, set), next);
            self.free_slices[z as usize] -= added;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::zones::TileCapacity;
    use super::*;
    use faer::sparse::SparseColMat;
    use rstest::rstest;

    const FF: usize = 0;
    const LUT: usize = 1;

    fn demand(resources: &[usize]) -> Demand {
        let mut demand = Demand::default();
        resources.iter().for_each(|&r| demand.add(r).unwrap());
        demand
    }

    fn control_sets(of_row: Vec<Option<u32>>, count: usize) -> ControlSets {
        ControlSets {
            shape: SliceShape {
                ffs: 8.0,
                lone_ffs: 4.0,
                ff_resource: FF,
                lone_demand: demand(&[FF]),
            },
            of_row,
            count,
            grouping: SliceGrouping::new(100.0),
        }
    }

    fn unlinked(merged_row: Vec<u32>, rows: usize) -> RowMerge {
        let originals = merged_row.len();
        let a = SparseColMat::try_new_from_triplets(originals, originals, &[]).unwrap();
        RowMerge::new(merged_row, rows, a.as_ref())
    }

    #[rstest]
    #[case::two_share_a_row(vec![1, 0, 1], &[10.0, 20.0], &[20.0, 10.0, 20.0])]
    #[case::rows_reordered(vec![2, 0, 1], &[1.0, 2.0, 3.0], &[3.0, 1.0, 2.0])]
    fn an_original_row_sits_at_its_merged_row(
        #[case] merged_row: Vec<u32>,
        #[case] merged_x: &[f64],
        #[case] x: &[f64],
    ) {
        let slices = SliceGroups {
            sets: control_sets(vec![None; merged_x.len()], 0),
            rows: unlinked(merged_row, merged_x.len()),
        };
        assert_eq!(slices.by_original_row(merged_x), x);
    }

    #[test]
    fn groups_hold_neighbours_of_one_control_set() {
        let of_row: Vec<Option<u32>> = (0..12).map(|i| Some(i % 2)).collect();
        let support = Support::new(vec![vec![0]; 12], vec![demand(&[FF]); 12], 1).unwrap();
        let positions: Vec<[f64; 2]> = (0..12).map(|i| [f64::from(i), 0.0]).collect();
        let mut groups = control_sets(of_row, 2).groups(&support, &positions);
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
        let asg = Assignment {
            level: ZoneLevel::build(&tiles, 1, 1),
            support: Support::new(vec![vec![0, 1]; 2], vec![demand(&[FF, LUT]); 2], 2).unwrap(),
            p: vec![0.9, 0.1, 0.8, 0.2],
        };
        let slices = SliceGroups {
            sets: control_sets(set.map(Some).to_vec(), 2),
            rows: unlinked(vec![0, 1], 2),
        };
        assert_eq!(slices.round(&asg, (1.0, 1.0)).unwrap(), zones);
    }
}
