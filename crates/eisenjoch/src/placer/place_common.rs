// SPDX-FileCopyrightText: 2018 gatecat <gatecat@ds0.me>
// SPDX-License-Identifier: ISC

//! Port of nextpnr's `common/place/place_common.{h,cc}` at `4d235150`, under the licence in
//! `LICENSE.nextpnr`: the wirelength model upstream placers score against, and the
//! legaliser for relative constraints.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::chipdb::{BelId, Loc};
use crate::common::PlaceStrength;
use crate::common::TimingPortClass;
use crate::context::Context;
use crate::netlist::{CellId, NetId, Property};
use crate::placer::PlacerError;

pub type WirelenT = i64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetricType {
    /// Drives placement decisions; weighted by slack when `timing_driven`.
    Cost { timing_driven: bool },
    /// Raw HPWL, for reporting.
    Wirelength,
}

const MAX_TIMING_WEIGHT: f64 = 5.0;
const SLACK_FALLOFF_NS: f64 = 5.0;
const RIPUP_PENALTY: WirelenT = 5;

fn on_global_buffer(ctx: &Context, cell: CellId) -> bool {
    let bel = ctx.design.cell(cell).bel;
    bel.is_some_and(|bel| ctx.bel_global_buf(bel))
}

/// HPWL of one net, optionally timing-weighted and then truncated as upstream casts it.
/// Zero for a global-buffer driver: it uses dedicated routing, and costing it would drag
/// placement toward the clock source. A global-buffer load is outside the box, but its
/// slack still counts.
pub fn get_net_metric(ctx: &Context, net: NetId, metric_type: MetricType) -> WirelenT {
    let net_info = ctx.design.net(net);
    let Some(driver) = net_info.driver() else {
        return 0;
    };
    let Some(driver_loc) = ctx.cell_loc(driver.cell) else {
        return 0;
    };
    if on_global_buffer(ctx, driver.cell) {
        return 0;
    }

    let timing_driven = metric_type
        == MetricType::Cost {
            timing_driven: true,
        }
        && ctx.port_timing_class(driver.cell, driver.port) != TimingPortClass::Ignore;

    let mut worst_slack = i32::MAX;
    let (mut xmin, mut xmax) = (driver_loc.x, driver_loc.x);
    let (mut ymin, mut ymax) = (driver_loc.y, driver_loc.y);
    for &load in net_info.users().iter().filter(|load| load.is_valid()) {
        let Some(load_loc) = ctx.cell_loc(load.cell) else {
            continue;
        };
        if timing_driven {
            worst_slack = worst_slack.min(-ctx.predict_arc_delay(net, load));
        }
        if on_global_buffer(ctx, load.cell) {
            continue;
        }
        xmin = xmin.min(load_loc.x);
        ymin = ymin.min(load_loc.y);
        xmax = xmax.max(load_loc.x);
        ymax = ymax.max(load_loc.y);
    }

    let hpwl = f64::from((ymax - ymin) + (xmax - xmin));
    if timing_driven {
        let weight = 1.0 + (-ctx.delay_ns(worst_slack) / SLACK_FALLOFF_NS).exp();
        (hpwl * MAX_TIMING_WEIGHT.min(weight)) as WirelenT
    } else {
        hpwl as WirelenT
    }
}

/// A net on several of the cell's ports counts once.
fn cell_metric(ctx: &Context, cell: CellId, metric_type: MetricType) -> WirelenT {
    let ports = ctx.design.cell(cell).ports().values();
    let nets: FxHashSet<NetId> = ports.filter_map(|port| port.net()).collect();
    nets.into_iter()
        .map(|net| get_net_metric(ctx, net, metric_type))
        .sum()
}

/// True when the cell is placed and its cluster constraints hold. A cluster child checks
/// only x and y against its root, as upstream does.
fn constraints_hold(ctx: &Context, cell: CellId) -> bool {
    let info = ctx.design.cell(cell);
    let Some(bel) = info.bel else {
        return false;
    };
    let Some(cluster) = info.cluster else {
        return true;
    };
    let root = ctx.cluster_root_cell(cluster);
    if root == cell {
        return ctx
            .cluster_placement(cluster, bel)
            .is_some_and(|placement| {
                placement
                    .into_iter()
                    .all(|(member, want)| ctx.design.cell(member).bel == Some(want))
            });
    }
    ctx.design.cell(root).bel.is_some_and(|root_bel| {
        let loc = ctx.chipdb().bel_loc(bel);
        let root_loc = ctx.chipdb().bel_loc(root_bel);
        let offset = ctx.cluster_offset(cell);
        (loc.x, loc.y) == (root_loc.x + offset.x, root_loc.y + offset.y)
    })
}

/// Yields `start, start+1, start-1, start+2, ...` within `[min, max]`,
/// continuing one way once the other runs off the end.
#[derive(Clone, Debug)]
pub struct IncreasingDiameterSearch {
    start: i32,
    min: i32,
    max: i32,
    diameter: i32,
    sign: i32,
}

impl IncreasingDiameterSearch {
    pub fn new(start: i32, min: i32, max: i32) -> Self {
        Self {
            start,
            min,
            max,
            diameter: 0,
            sign: 0,
        }
    }

    fn unclamped(&self) -> i32 {
        self.start + self.sign * self.diameter
    }
}

impl Iterator for IncreasingDiameterSearch {
    type Item = i32;

    fn next(&mut self) -> Option<i32> {
        if self.diameter > self.max - self.min {
            return None;
        }
        let value = self.unclamped().max(self.min).min(self.max);
        if self.sign == 0 {
            self.sign = 1;
            self.diameter = 1;
        } else if self.sign == -1 {
            self.sign = 1;
            if self.unclamped() > self.max {
                self.sign = -1;
            }
            self.diameter += 1;
        } else {
            self.sign = -1;
            if self.unclamped() < self.min {
                self.sign = 1;
                self.diameter += 1;
            }
        }
        Some(value)
    }
}

struct ConstraintLegaliser {
    cost: MetricType,
    ripped_cells: FxHashSet<CellId>,
    old_locations: FxHashMap<CellId, Loc>,
    cells_of_cluster: FxHashMap<CellId, Vec<CellId>>,
}

/// True unless a cell too strongly bound to rip up sits on `bel` or in its tile.
fn can_rip_up_tile(ctx: &Context, bel: BelId) -> bool {
    let loc = ctx.chipdb().bel_loc(bel);
    ctx.bels_by_tile(loc.x, loc.y).into_iter().all(|other| {
        ctx.conflicting_bel_cell(other)
            .is_none_or(|cell| ctx.design.cell(cell).bel_strength < PlaceStrength::Strong)
    })
}

/// The BELs of `cell`, or of its whole cluster, with `cell` on `bel`. `None` when a BEL
/// does not fit or its tile cannot be ripped up.
fn placement_at(ctx: &Context, cell: CellId, bel: BelId) -> Option<Vec<(CellId, BelId)>> {
    let info = ctx.design.cell(cell);
    let placement = match info.cluster {
        Some(cluster) => ctx.cluster_placement(cluster, bel)?,
        None => ctx
            .bel(bel)
            .is_valid_for_cell_type(info.cell_type)
            .then(|| vec![(cell, bel)])?,
    };
    placement
        .iter()
        .all(|&(_, bel)| can_rip_up_tile(ctx, bel))
        .then_some(placement)
}

/// The first placement of `cell` that fits, searching outward from `from`.
fn nearest_placement(ctx: &Context, cell: CellId, from: Loc) -> Option<Vec<(CellId, BelId)>> {
    let xs = IncreasingDiameterSearch::new(from.x, 0, ctx.grid_dim_x() - 1);
    let ys = IncreasingDiameterSearch::new(from.y, 0, ctx.grid_dim_y() - 1);
    let zs = IncreasingDiameterSearch::new(from.z, 0, ctx.tile_bel_dim_z(from.x, from.y));
    for x in xs {
        for y in ys.clone() {
            for z in zs.clone() {
                let bel = ctx.bel_by_location(Loc::new(x, y, z));
                let placement = bel.and_then(|bel| placement_at(ctx, cell, bel));
                if placement.is_some() {
                    return placement;
                }
            }
        }
    }
    None
}

impl ConstraintLegaliser {
    fn new(ctx: &Context) -> Result<Self, PlacerError> {
        let location = |bel| ctx.chipdb().bel_loc(bel);
        let mut cells_of_cluster: FxHashMap<CellId, Vec<CellId>> = FxHashMap::default();
        for (id, cell) in ctx.design.iter_alive_cells() {
            if let Some(cluster) = cell.cluster {
                cells_of_cluster.entry(cluster).or_default().push(id);
            }
        }
        Ok(Self {
            cost: MetricType::Cost {
                timing_driven: ctx.timing_driven()?,
            },
            ripped_cells: FxHashSet::default(),
            old_locations: ctx
                .design
                .iter_alive_cells()
                .map(|(id, cell)| (id, cell.bel.map_or(Loc::new(0, 0, 0), location)))
                .collect(),
            cells_of_cluster,
        })
    }

    /// A cluster is legalised through its root. False when no location fits.
    fn legalise_cell(&mut self, ctx: &mut Context, cell: CellId) -> bool {
        let cluster = ctx.design.cell(cell).cluster;
        if cluster.is_some_and(|cluster| ctx.cluster_root_cell(cluster) != cell) {
            return true;
        }
        if constraints_hold(ctx, cell) {
            if let Some(cluster) = cluster {
                for &member in &self.cells_of_cluster[&cluster] {
                    ctx.design.cell_mut(member).bel_strength = PlaceStrength::Strong;
                }
            }
            return true;
        }

        let from = match ctx.design.cell(cell).bel {
            Some(bel) => ctx.chipdb().bel_loc(bel),
            None => self.old_locations[&cell],
        };
        let Some(placement) = nearest_placement(ctx, cell, from) else {
            return false;
        };
        for (member, _) in &placement {
            if let Some(bel) = ctx.design.cell(*member).bel {
                ctx.unbind_bel(bel);
            }
        }
        for &(member, bel) in &placement {
            if ctx.conflicting_bel_cell(bel).is_some() {
                self.rip_up(ctx, bel);
            }
            assert!(
                ctx.bind_bel(bel, member, PlaceStrength::Strong),
                "target BEL was just freed but the bind failed"
            );
            self.ripped_cells.remove(&member);
        }
        for &(_, bel) in &placement {
            let loc = ctx.chipdb().bel_loc(bel);
            for neighbour in ctx.bels_by_tile(loc.x, loc.y) {
                let is_member = placement.iter().any(|&(_, bel)| bel == neighbour);
                if !is_member
                    && ctx.conflicting_bel_cell(neighbour).is_some()
                    && !ctx.is_bel_location_valid(neighbour)
                {
                    self.rip_up(ctx, neighbour);
                }
            }
        }
        assert!(
            constraints_hold(ctx, cell),
            "cell is still unconstrained after a placement that placement_at accepted"
        );
        true
    }

    fn rip_up(&mut self, ctx: &mut Context, bel: BelId) {
        let cell = ctx.conflicting_bel_cell(bel).expect("the BEL is occupied");
        assert!(
            ctx.design.cell(cell).bel_strength < PlaceStrength::Strong,
            "placement_at admitted a tile holding a strongly bound cell"
        );
        ctx.unbind_bel(bel);
        self.ripped_cells.insert(cell);
    }

    /// Place a ripped-up cell, following the chain of cells it displaces. The search
    /// diameter persists along the chain, as upstream; a reset would change the RNG draws.
    fn place_ripped_cell(&self, ctx: &mut Context, start: CellId) {
        let mut current = Some(start);
        let mut diameter = 1;
        while let Some(cell) = current {
            if let Some(bel) = ctx.design.cell(cell).bel {
                ctx.unbind_bel(bel);
            }
            let best = self.cheapest_random_bel(ctx, cell, &mut diameter);
            current = ctx.conflicting_bel_cell(best);
            if current.is_some() {
                ctx.unbind_bel(best);
            }
            bind_weakly(ctx, best, cell);
            annotate_bel(ctx, cell, best);
        }
    }

    /// Draws BELs in a growing window until one round has found a legal one. An occupied
    /// BEL costs more, so a free one wins unless the taken one is much better. Regions are
    /// tile rectangles here, not upstream's BEL sets.
    fn cheapest_random_bel(&self, ctx: &mut Context, cell: CellId, diameter: &mut i32) -> BelId {
        let info = ctx.design.cell(cell);
        let (cell_type, region) = (info.cell_type, info.region);
        let bels = ctx.bels_valid_for_cell_type(cell_type);
        let old_loc = self.old_locations[&cell];
        let mut draws = 0;
        let mut best: Option<(WirelenT, BelId)> = None;
        loop {
            draws += 1;
            if draws >= (5 * *diameter) {
                draws = 0;
                if *diameter < ctx.grid_dim_x().max(ctx.grid_dim_y()) {
                    *diameter += 1;
                }
                if let Some((_, bel)) = best {
                    return bel;
                }
            }

            let x = old_loc.x - (*diameter / 2) + ctx.rng_mut().rng_n(*diameter);
            let y = old_loc.y - (*diameter / 2) + ctx.rng_mut().rng_n(*diameter);
            let in_tile = ctx.bucket_grid(&bels).at(x, y);
            if in_tile.is_empty() {
                continue;
            }
            let bel = in_tile[ctx.rng_mut().rng_n(in_tile.len() as i32) as usize];
            if region.is_some_and(|region| !ctx.is_bel_in_region(bel, region))
                || !ctx.bel(bel).is_valid_for_cell_type(cell_type)
            {
                continue;
            }
            let occupant = ctx.conflicting_bel_cell(bel);
            let usable = match occupant.map(|occupant| ctx.design.cell(occupant)) {
                Some(other) => {
                    other.bel_strength <= PlaceStrength::Strong && other.cluster.is_none()
                }
                None => ctx.bel(bel).is_available(),
            };
            if !usable {
                continue;
            }

            if occupant.is_some() {
                ctx.unbind_bel(bel);
            }
            bind_weakly(ctx, bel, cell);
            if ctx.is_bel_location_valid(bel) {
                let penalty = occupant.map_or(1, |_| RIPUP_PENALTY);
                let metric = cell_metric(ctx, cell, self.cost) * penalty;
                if best.is_none_or(|(best_metric, _)| metric < best_metric) {
                    best = Some((metric, bel));
                }
            }
            ctx.unbind_bel(bel);
            if let Some(occupant) = occupant {
                bind_weakly(ctx, bel, occupant);
            }
        }
    }

    /// The number of cells that moved or are unplaced.
    fn displaced_cells(&self, ctx: &Context, point: &str) -> usize {
        let moved = self.old_locations.iter().filter(|&(&cell, &old)| {
            let bel = ctx.design.cell(cell).bel;
            bel.is_none_or(|bel| ctx.chipdb().bel_loc(bel) != old)
        });
        let moved = moved.count();
        log::debug!("relative constraints: {moved} cells moved or unplaced after {point}");
        moved
    }
}

fn bind_weakly(ctx: &mut Context, bel: BelId, cell: CellId) {
    assert!(
        ctx.bind_bel(bel, cell, PlaceStrength::Weak),
        "BEL was free or just freed but the bind failed"
    );
}

/// Record the BEL on the cell, as upstream, so that re-reading the design reproduces it.
fn annotate_bel(ctx: &mut Context, cell: CellId, bel: BelId) {
    let name = ctx.chipdb().bel_name(bel).to_owned();
    let key = ctx.id("BEL");
    let attrs = &mut ctx.design.cell_mut(cell).attrs;
    attrs.insert(key, Property::string(name));
}

fn cell_ids(ctx: &Context) -> Vec<CellId> {
    ctx.design.iter_alive_cells().map(|(id, _)| id).collect()
}

/// True when the pass had to move something.
pub fn legalise_relative_constraints(ctx: &mut Context) -> Result<bool, PlacerError> {
    ctx.ensure_bel_buckets();
    let mut legaliser = ConstraintLegaliser::new(ctx)?;
    let fault = |ctx: &Context, cell: CellId, problem: &str| {
        let name = ctx.name_of(ctx.design.cell(cell).name);
        Err(PlacerError::PlacementFailed(format!("{problem} '{name}'")))
    };

    for cell in cell_ids(ctx) {
        if !legaliser.legalise_cell(ctx, cell) {
            return fault(ctx, cell, "failed to place chain starting at cell");
        }
    }
    if legaliser.displaced_cells(ctx, "legalising chains") == 0 {
        return Ok(false);
    }

    let mut ripped: Vec<CellId> = legaliser.ripped_cells.iter().copied().collect();
    ripped.sort_unstable();
    for cell in ripped {
        legaliser.place_ripped_cell(ctx, cell);
    }
    let displaced = legaliser.displaced_cells(ctx, "replacing ripped up cells");

    match cell_ids(ctx)
        .into_iter()
        .find(|&cell| !constraints_hold(ctx, cell))
    {
        Some(cell) => fault(ctx, cell, "constraint satisfaction check failed for cell"),
        None => Ok(displaced > 0),
    }
}
