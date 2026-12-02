//! Upstream placer1 cost model: bounding-box wirelength plus criticality-weighted
//! arc delay. Unlike upstream, touched nets' boxes are recomputed outright rather
//! than updated through extremity counts; the numbers are the same.

use rustc_hash::FxHashMap;

use crate::context::Context;
use crate::netlist::{CellId, NetId};
use crate::sta::{NetSink, StaSession};

use super::config::RefineCfg;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct BoundingBox {
    pub x0: i32,
    pub x1: i32,
    pub y0: i32,
    pub y1: i32,
}

impl BoundingBox {
    #[inline]
    fn hpwl(&self, cfg: &RefineCfg) -> i64 {
        (cfg.hpwl_scale_x * (self.x1 - self.x0) + cfg.hpwl_scale_y * (self.y1 - self.y0)) as i64
    }
}

/// Per-net cost state, indexed densely like upstream's `NetInfo::udata`.
pub(super) struct CostModel {
    nets: Vec<NetId>,
    ignored: Vec<bool>,
    bounds: Vec<BoundingBox>,
    /// Indexed `[net][user]`.
    arc_cost: Vec<Vec<f64>>,
    nets_of_cell: FxHashMap<CellId, Vec<usize>>,
    pub wirelen: i64,
    pub timing: f64,
}

pub(super) struct Staged {
    touched: Vec<(usize, BoundingBox, Vec<f64>)>,
    pub wirelen_delta: i64,
    pub timing_delta: f64,
}

impl CostModel {
    pub(super) fn build(ctx: &Context) -> Self {
        let nets: Vec<NetId> = ctx.design.iter_alive_nets().map(|(id, _)| id).collect();
        let index: FxHashMap<NetId, usize> =
            nets.iter().enumerate().map(|(i, &n)| (n, i)).collect();

        let mut nets_of_cell: FxHashMap<CellId, Vec<usize>> = FxHashMap::default();
        for (cell_id, _) in ctx.design.iter_alive_cells() {
            let cell = ctx.cell(cell_id);
            let mut owned: Vec<usize> = cell
                .ports()
                .filter_map(|pin| cell.port_net(pin.port))
                .filter_map(|net| index.get(&net).copied())
                .collect();
            owned.sort_unstable();
            owned.dedup();
            nets_of_cell.insert(cell_id, owned);
        }

        let n = nets.len();
        Self {
            nets,
            ignored: vec![false; n],
            bounds: vec![BoundingBox::default(); n],
            arc_cost: vec![Vec::new(); n],
            nets_of_cell,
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
        match ctx.design.cell(driver.cell).bel {
            None => true,
            Some(bel) => ctx.bel_global_buf(bel),
        }
    }

    fn net_bounds(ctx: &Context, net: NetId) -> BoundingBox {
        let info = ctx.design.net(net);
        let driver = info
            .driver()
            .expect("ignored nets are filtered before bounds are taken");
        let driver_bel = ctx
            .design
            .cell(driver.cell)
            .bel
            .expect("ignored nets are filtered before bounds are taken");
        let dloc = ctx.chipdb().bel_loc(driver_bel);
        let mut bb = BoundingBox {
            x0: dloc.x,
            x1: dloc.x,
            y0: dloc.y,
            y1: dloc.y,
        };
        for &user in info.users().iter() {
            if !user.is_valid() {
                continue;
            }
            let Some(bel) = ctx.design.cell(user.cell).bel else {
                continue;
            };
            let loc = ctx.chipdb().bel_loc(bel);
            bb.x0 = bb.x0.min(loc.x);
            bb.x1 = bb.x1.max(loc.x);
            bb.y0 = bb.y0.min(loc.y);
            bb.y1 = bb.y1.max(loc.y);
        }
        bb
    }

    /// Arc delay weighted by criticality raised to `crit_exp`.
    fn arc_costs(ctx: &Context, sta: Option<&StaSession>, net: NetId, cfg: &RefineCfg) -> Vec<f64> {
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
                let crit = sta
                    .normalised_criticality(sink, cfg.crit_norm)
                    .expect("every user of a live net is a sink of the session")
                    .unwrap_or(0.0);
                let delay = ctx.delay_ns(ctx.predict_arc_delay(net, pin));
                delay * crit.powf(cfg.crit_exp)
            })
            .collect()
    }

    /// Recompute all totals from scratch. Run once per outer iteration, as
    /// upstream does, so incremental rounding error cannot accumulate.
    pub(super) fn refresh(&mut self, ctx: &Context, sta: Option<&StaSession>, cfg: &RefineCfg) {
        self.wirelen = 0;
        self.timing = 0.0;
        for i in 0..self.nets.len() {
            let net = self.nets[i];
            self.ignored[i] = Self::is_ignored(ctx, net);
            if self.ignored[i] {
                self.bounds[i] = BoundingBox::default();
                self.arc_cost[i].clear();
                continue;
            }
            self.bounds[i] = Self::net_bounds(ctx, net);
            self.arc_cost[i] = Self::arc_costs(ctx, sta, net, cfg);
            self.wirelen += self.bounds[i].hpwl(cfg);
            self.timing += self.arc_cost[i].iter().sum::<f64>();
        }
    }

    /// Rescore every net touched by `cells` against the current bindings. Call
    /// after applying the move, then [`commit`](Self::commit) or unwind and drop.
    pub(super) fn stage(
        &self,
        ctx: &Context,
        sta: Option<&StaSession>,
        cfg: &RefineCfg,
        cells: &[CellId],
    ) -> Staged {
        let mut seen: Vec<usize> = cells
            .iter()
            .filter_map(|c| self.nets_of_cell.get(c))
            .flatten()
            .copied()
            .collect();
        seen.sort_unstable();
        seen.dedup();

        let mut staged = Staged {
            touched: Vec::with_capacity(seen.len()),
            wirelen_delta: 0,
            timing_delta: 0.0,
        };
        for i in seen {
            if self.ignored[i] {
                continue;
            }
            let net = self.nets[i];
            let bb = Self::net_bounds(ctx, net);
            let arcs = Self::arc_costs(ctx, sta, net, cfg);
            staged.wirelen_delta += bb.hpwl(cfg) - self.bounds[i].hpwl(cfg);
            staged.timing_delta += arcs.iter().sum::<f64>() - self.arc_cost[i].iter().sum::<f64>();
            staged.touched.push((i, bb, arcs));
        }
        staged
    }

    /// Zero means criticality came back flat and the timing term is inert.
    pub(super) fn critical_arcs(&self) -> usize {
        self.arc_cost.iter().flatten().filter(|&&c| c > 0.0).count()
    }

    pub(super) fn commit(&mut self, staged: Staged) {
        for (i, bb, arcs) in staged.touched {
            self.bounds[i] = bb;
            self.arc_cost[i] = arcs;
        }
        self.wirelen += staged.wirelen_delta;
        self.timing += staged.timing_delta;
    }
}
