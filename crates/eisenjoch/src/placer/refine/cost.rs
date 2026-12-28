//! Upstream placer1 cost model: bounding-box wirelength plus criticality-weighted
//! arc delay. Boxes update through edge counts as upstream's do; arc weights are
//! cached per refresh, and a move rescores only the arcs whose ends moved.

use std::cmp::Ordering;

use rustc_hash::FxHashMap;

use crate::context::Context;
use crate::netlist::{CellId, CellPin, NetId};
use crate::sta::{NetSink, StaSession};

use super::config::RefineCfg;
use super::exit_delay::ArcDelays;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BoundingBox {
    pub x0: i32,
    pub x1: i32,
    pub y0: i32,
    pub y1: i32,
}

/// Pins on each edge of a net's box: `[x0, x1, y0, y1]`.
type EdgeCounts = [u32; 4];

impl BoundingBox {
    fn around(x: i32, y: i32) -> Self {
        Self {
            x0: x,
            x1: x,
            y0: y,
            y1: y,
        }
    }

    fn include(&mut self, x: i32, y: i32) {
        self.x0 = self.x0.min(x);
        self.x1 = self.x1.max(x);
        self.y0 = self.y0.min(y);
        self.y1 = self.y1.max(y);
    }

    fn counts(&self, points: impl Iterator<Item = (i32, i32)>) -> EdgeCounts {
        let mut c = [0u32; 4];
        for (x, y) in points {
            c[0] += u32::from(x == self.x0);
            c[1] += u32::from(x == self.x1);
            c[2] += u32::from(y == self.y0);
            c[3] += u32::from(y == self.y1);
        }
        c
    }

    fn remove(&self, c: &mut EdgeCounts, (x, y): (i32, i32)) {
        c[0] -= u32::from(x == self.x0);
        c[1] -= u32::from(x == self.x1);
        c[2] -= u32::from(y == self.y0);
        c[3] -= u32::from(y == self.y1);
    }

    fn add(&mut self, c: &mut EdgeCounts, (x, y): (i32, i32)) {
        Self::grow(&mut self.x0, &mut c[0], x, Ordering::Less);
        Self::grow(&mut self.x1, &mut c[1], x, Ordering::Greater);
        Self::grow(&mut self.y0, &mut c[2], y, Ordering::Less);
        Self::grow(&mut self.y1, &mut c[3], y, Ordering::Greater);
    }

    /// Counts a pin on the edge at `bound`, or moves the edge out to it when it lies `outward`.
    fn grow(bound: &mut i32, count: &mut u32, value: i32, outward: Ordering) {
        match value.cmp(bound) {
            Ordering::Equal => *count += 1,
            side if side == outward => {
                *bound = value;
                *count = 1;
            }
            _ => {}
        }
    }

    #[inline]
    fn hpwl(&self, cfg: &RefineCfg) -> i64 {
        (cfg.hpwl_scale_x * (self.x1 - self.x0) + cfg.hpwl_scale_y * (self.y1 - self.y0)) as i64
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Pin {
    Driver,
    User(u32),
}

/// Per-net cost state, indexed densely like upstream's `NetInfo::udata`.
pub(super) struct CostModel<'a> {
    arc_delays: &'a ArcDelays,
    nets: Vec<NetId>,
    ignored: Vec<bool>,
    bounds: Vec<BoundingBox>,
    edge_counts: Vec<EdgeCounts>,
    /// Committed tile of every cell on a costed net.
    loc_of_cell: FxHashMap<CellId, (i32, i32)>,
    /// Indexed `[net][user]`.
    arc_cost: Vec<Vec<f64>>,
    /// Criticality raised to `crit_exp`, fixed between refreshes; indexed `[net][user]`.
    arc_weight: Vec<Vec<f64>>,
    /// Each cell's pins as `(net index, role)`.
    pins_of_cell: FxHashMap<CellId, Vec<(usize, Pin)>>,
    pub wirelen: i64,
    pub timing: f64,
}

enum ArcUpdate {
    All(Vec<f64>),
    Users(Vec<(usize, f64)>),
}

pub(super) struct Staged {
    touched: Vec<(usize, BoundingBox, EdgeCounts, ArcUpdate)>,
    moved: Vec<(CellId, (i32, i32))>,
    pub wirelen_delta: i64,
    pub timing_delta: f64,
}

impl<'a> CostModel<'a> {
    pub(super) fn build(ctx: &Context, arc_delays: &'a ArcDelays) -> Self {
        let nets: Vec<NetId> = ctx.design.iter_alive_nets().map(|(id, _)| id).collect();
        let mut pins_of_cell: FxHashMap<CellId, Vec<(usize, Pin)>> = FxHashMap::default();
        for (i, &net) in nets.iter().enumerate() {
            let info = ctx.design.net(net);
            if let Some(driver) = info.driver() {
                pins_of_cell
                    .entry(driver.cell)
                    .or_default()
                    .push((i, Pin::Driver));
            }
            for (user, &pin) in info.users().iter().enumerate() {
                if pin.is_valid() {
                    let user = u32::try_from(user).expect("net user index fits in u32");
                    pins_of_cell
                        .entry(pin.cell)
                        .or_default()
                        .push((i, Pin::User(user)));
                }
            }
        }

        let n = nets.len();
        Self {
            arc_delays,
            nets,
            ignored: vec![false; n],
            bounds: vec![BoundingBox::default(); n],
            edge_counts: vec![[0; 4]; n],
            loc_of_cell: FxHashMap::default(),
            arc_cost: vec![Vec::new(); n],
            arc_weight: vec![Vec::new(); n],
            pins_of_cell,
            wirelen: 0,
            timing: 0.0,
        }
    }

    /// Upstream `ignore_net`: no driver, an unplaced driver, or a global-buffer driver.
    fn is_ignored(ctx: &Context, net: NetId) -> bool {
        let info = ctx.design.net(net);
        let Some(driver) = info.driver() else {
            return true;
        };
        ctx.cell_loc(driver.cell).is_none()
            || ctx
                .design
                .cell(driver.cell)
                .bel
                .is_some_and(|bel| ctx.bel_global_buf(bel))
    }

    fn cell_loc(ctx: &Context, cell: CellId) -> Option<(i32, i32)> {
        ctx.cell_loc(cell).map(|loc| (loc.x, loc.y))
    }

    fn pin_locs(ctx: &Context, net: NetId) -> impl Iterator<Item = (i32, i32)> + '_ {
        let info = ctx.design.net(net);
        let driver = info
            .driver()
            .expect("ignored nets are filtered before bounds are taken");
        std::iter::once(driver.cell)
            .chain(info.users().iter().filter(|u| u.is_valid()).map(|u| u.cell))
            .filter_map(move |cell| Self::cell_loc(ctx, cell))
    }

    fn net_bounds(ctx: &Context, net: NetId) -> (BoundingBox, EdgeCounts) {
        let mut locs = Self::pin_locs(ctx, net);
        let (x, y) = locs.next().expect("the driver of a costed net is placed");
        let mut bb = BoundingBox::around(x, y);
        locs.for_each(|(x, y)| bb.include(x, y));
        let counts = bb.counts(Self::pin_locs(ctx, net));
        (bb, counts)
    }

    /// Criticality raised to `crit_exp` per user; empty without timing or above the fanout threshold.
    fn arc_weights(
        sta: Option<&StaSession>,
        ctx: &Context,
        net: NetId,
        cfg: &RefineCfg,
    ) -> Vec<f64> {
        let info = ctx.design.net(net);
        let Some(sta) = sta else {
            return Vec::new();
        };
        if info.users().len() >= cfg.timing_fanout_thresh {
            return Vec::new();
        }
        info.users()
            .iter()
            .enumerate()
            .map(|(user, &pin)| {
                if !pin.is_valid() {
                    return 0.0;
                }
                let sink = NetSink {
                    net,
                    user: u32::try_from(user).expect("net user index fits in u32"),
                };
                sta.normalised_criticality(sink, cfg.crit_norm)
                    .expect("every user of a live net is a sink of the session")
                    .unwrap_or(0.0)
                    .powf(cfg.crit_exp)
            })
            .collect()
    }

    /// Predicted arc delay times its cached weight.
    fn arc_cost(&self, ctx: &Context, net: NetId, pin: CellPin, weight: f64) -> f64 {
        match weight == 0.0 {
            true => 0.0,
            false => ctx.delay_ns(self.arc_delays.predict(ctx, net, pin)) * weight,
        }
    }

    fn arc_costs(&self, ctx: &Context, net: NetId, weights: &[f64]) -> Vec<f64> {
        let users = ctx.design.net(net).users();
        weights
            .iter()
            .zip(users)
            .map(|(&weight, &pin)| self.arc_cost(ctx, net, pin, weight))
            .collect()
    }

    /// Recompute all totals from scratch. Run once per outer iteration, as
    /// upstream does, so incremental rounding error cannot accumulate.
    pub(super) fn refresh(&mut self, ctx: &Context, sta: Option<&StaSession>, cfg: &RefineCfg) {
        self.wirelen = 0;
        self.timing = 0.0;
        self.loc_of_cell = self
            .pins_of_cell
            .keys()
            .filter_map(|&cell| Some((cell, Self::cell_loc(ctx, cell)?)))
            .collect();
        for i in 0..self.nets.len() {
            let net = self.nets[i];
            self.ignored[i] = Self::is_ignored(ctx, net);
            if self.ignored[i] {
                self.bounds[i] = BoundingBox::default();
                self.edge_counts[i] = [0; 4];
                self.arc_cost[i].clear();
                self.arc_weight[i].clear();
                continue;
            }
            (self.bounds[i], self.edge_counts[i]) = Self::net_bounds(ctx, net);
            self.arc_weight[i] = Self::arc_weights(sta, ctx, net, cfg);
            self.arc_cost[i] = self.arc_costs(ctx, net, &self.arc_weight[i]);
            self.wirelen += self.bounds[i].hpwl(cfg);
            self.timing += self.arc_cost[i].iter().sum::<f64>();
        }
    }

    /// Net `i`'s box after its pins in `group` move from their committed tiles to their current ones.
    fn moved_bounds(
        &self,
        ctx: &Context,
        i: usize,
        group: &[(usize, Pin, CellId)],
    ) -> (BoundingBox, EdgeCounts) {
        let mut bb = self.bounds[i];
        let mut counts = self.edge_counts[i];
        for &(_, _, cell) in group {
            bb.remove(&mut counts, self.loc_of_cell[&cell]);
        }
        for &(_, _, cell) in group {
            let loc = Self::cell_loc(ctx, cell).expect("a moved cell is placed");
            bb.add(&mut counts, loc);
        }
        match counts.contains(&0) {
            true => Self::net_bounds(ctx, self.nets[i]),
            false => (bb, counts),
        }
    }

    /// Rescore every net touched by `cells` against the current bindings. Call
    /// after applying the move, then [`commit`](Self::commit) or unwind and drop.
    pub(super) fn stage(&self, ctx: &Context, cfg: &RefineCfg, cells: &[CellId]) -> Staged {
        let mut pins: Vec<(usize, Pin, CellId)> = cells
            .iter()
            .filter_map(|&c| self.pins_of_cell.get(&c).map(|p| (c, p)))
            .flat_map(|(c, p)| p.iter().map(move |&(i, pin)| (i, pin, c)))
            .collect();
        let moved: Vec<(CellId, (i32, i32))> = cells
            .iter()
            .filter_map(|&c| Some((c, Self::cell_loc(ctx, c)?)))
            .collect();
        pins.sort_unstable();
        pins.dedup();

        let mut staged = Staged {
            touched: Vec::new(),
            moved,
            wirelen_delta: 0,
            timing_delta: 0.0,
        };
        for group in pins.chunk_by(|a, b| a.0 == b.0) {
            let i = group[0].0;
            if self.ignored[i] {
                continue;
            }
            let net = self.nets[i];
            let (bb, counts) = self.moved_bounds(ctx, i, group);
            let weights = &self.arc_weight[i];
            let update =
                match weights.is_empty() || group.iter().any(|&(_, pin, _)| pin == Pin::Driver) {
                    true => {
                        let arcs = self.arc_costs(ctx, net, weights);
                        staged.timing_delta +=
                            arcs.iter().sum::<f64>() - self.arc_cost[i].iter().sum::<f64>();
                        ArcUpdate::All(arcs)
                    }
                    false => {
                        let users = ctx.design.net(net).users();
                        let arcs: Vec<(usize, f64)> = group
                            .iter()
                            .map(|&(_, pin, _)| {
                                let Pin::User(user) = pin else {
                                    unreachable!("driver groups recompute every arc")
                                };
                                let user = user as usize;
                                (user, self.arc_cost(ctx, net, users[user], weights[user]))
                            })
                            .collect();
                        staged.timing_delta += arcs
                            .iter()
                            .map(|&(user, c)| c - self.arc_cost[i][user])
                            .sum::<f64>();
                        ArcUpdate::Users(arcs)
                    }
                };
            staged.wirelen_delta += bb.hpwl(cfg) - self.bounds[i].hpwl(cfg);
            staged.touched.push((i, bb, counts, update));
        }
        staged
    }

    /// Sets every arc weight and rebuilds the timing total, in place of a timing session.
    #[cfg(test)]
    pub(super) fn weigh_arcs(&mut self, ctx: &Context, weight: impl Fn(NetId, usize) -> f64) {
        for i in (0..self.nets.len()).filter(|&i| !self.ignored[i]) {
            let net = self.nets[i];
            let users = ctx.design.net(net).users().len();
            self.arc_weight[i] = (0..users).map(|user| weight(net, user)).collect();
            self.arc_cost[i] = self.arc_costs(ctx, net, &self.arc_weight[i]);
        }
        self.timing = self.arc_cost.iter().flatten().sum();
    }

    /// Zero means criticality came back flat and the timing term is inert.
    pub(super) fn critical_arcs(&self) -> usize {
        self.arc_cost.iter().flatten().filter(|&&c| c > 0.0).count()
    }

    pub(super) fn commit(&mut self, staged: Staged) {
        for (i, bb, counts, update) in staged.touched {
            self.bounds[i] = bb;
            self.edge_counts[i] = counts;
            match update {
                ArcUpdate::All(arcs) => self.arc_cost[i] = arcs,
                ArcUpdate::Users(arcs) => arcs
                    .into_iter()
                    .for_each(|(user, c)| self.arc_cost[i][user] = c),
            }
        }
        for (cell, loc) in staged.moved {
            self.loc_of_cell.insert(cell, loc);
        }
        self.wirelen += staged.wirelen_delta;
        self.timing += staged.timing_delta;
    }
}
