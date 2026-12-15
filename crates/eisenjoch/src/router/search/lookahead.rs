//! Routing-cost lookahead per driver-BEL class: a BFS from each class's output pins
//! gives its reachable wires and its cheapest cost per tile of advance, so
//! `manhattan × rate` is an admissible estimate for nets of that class.

use crate::chipdb::{ChipDb, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::read_packed;
use rustc_hash::FxHashMap;

use super::astar::default_pip_cost;

pub type LookaheadClass = u32;

/// No class known: no reachability gating, and the loosest-rate class for h.
pub const UNKNOWN_CLASS: LookaheadClass = LookaheadClass::MAX;

const LONGLINE_REACH_TILES: i32 = 13;

/// A representative-tile pip before span costing. `None` in its slot marks a pip
/// with no valid source or destination wire.
struct RawPip {
    orig_cost: i64,
    span: i64,
    src_wire: i32,
}

/// A pip under the lookahead's span-aware cost.
struct RatedPip {
    cost: i64,
    span: i64,
    src_wire: i32,
}

fn wires_by_const_value(
    chipdb: &ChipDb,
    rep_of_type: &[Option<i32>],
) -> FxHashMap<i32, Vec<(usize, i32)>> {
    let mut tied: FxHashMap<i32, Vec<(usize, i32)>> = FxHashMap::default();
    for tt in (0..rep_of_type.len()).filter(|&tt| rep_of_type[tt].is_some()) {
        let wires = chipdb.tile_type_by_index(tt as i32).wires.get();
        for (wi, wire) in wires.iter().enumerate() {
            let const_value = wire.const_value;
            if const_value != 0 {
                tied.entry(const_value).or_default().push((tt, wi as i32));
            }
        }
    }
    tied
}

pub struct Lookahead {
    /// Per-class min cost per tile, as a (num, den) rational so floor division stays admissible.
    rates: Vec<(i64, i64)>,
    class_of_bel_type: FxHashMap<i32, LookaheadClass>,
    /// The smallest-rate class, so unknown drivers stay admissible.
    default_class: LookaheadClass,
    class_names: Vec<String>,
    /// `[class][tile_type][wire_idx]`: whether the wire is in the class's reachability closure.
    reachable: Vec<Vec<Vec<bool>>>,
    /// `[tile_type][pip_idx]` cost `floor(base * sqrt(span)) + floor(orig_delay / span)`,
    /// where `base` is the cheapest span-1 pip's delay and `span` the dst node's diameter.
    pip_costs: Vec<Vec<i64>>,
}

impl Lookahead {
    pub fn build(ctx: &Context) -> Self {
        let chipdb = ctx.chipdb();
        let w = chipdb.width();
        let h = chipdb.height();
        let num_tile_types = chipdb.num_tile_types();

        let is_interior = |tile: i32| -> bool {
            let (x, y) = chipdb.tile_xy(tile);
            x >= LONGLINE_REACH_TILES
                && x < w - LONGLINE_REACH_TILES
                && y >= LONGLINE_REACH_TILES
                && y < h - LONGLINE_REACH_TILES
        };
        let mut interior_rep_of_type: Vec<Option<i32>> = vec![None; num_tile_types];
        for tile in 0..(w * h) {
            let tt = chipdb.tile_type_index(tile) as usize;
            match interior_rep_of_type[tt] {
                None => interior_rep_of_type[tt] = Some(tile),
                Some(curr) if !is_interior(curr) && is_interior(tile) => {
                    interior_rep_of_type[tt] = Some(tile);
                }
                _ => {}
            }
        }

        let mut adj_per_tt: Vec<Vec<Vec<i32>>> = Vec::with_capacity(num_tile_types);
        let mut wires_per_tt: Vec<usize> = Vec::with_capacity(num_tile_types);
        for tt in 0..num_tile_types {
            let tt_data = chipdb.tile_type_by_index(tt as i32);
            let n_wires = tt_data.wires.len();
            wires_per_tt.push(n_wires);
            let mut adj = vec![Vec::new(); n_wires];
            for pip in tt_data.pips.get() {
                let src: i32 = unsafe { read_packed!(*pip, src_wire) };
                let dst: i32 = unsafe { read_packed!(*pip, dst_wire) };
                if src >= 0 && (src as usize) < n_wires && dst >= 0 {
                    adj[src as usize].push(dst);
                }
            }
            adj_per_tt.push(adj);
        }

        let mut node_share: FxHashMap<(usize, i32), Vec<(usize, i32)>> = FxHashMap::default();
        for tt in 0..num_tile_types {
            let Some(rep) = interior_rep_of_type[tt] else {
                continue;
            };
            for wi in 0..wires_per_tt[tt] {
                let wire = WireId::new(rep, wi as i32);
                let mut peers: Vec<(usize, i32)> = Vec::new();
                chipdb.node_wires_cb(wire, |peer| {
                    let ptt = chipdb.tile_type_index(peer.tile()) as usize;
                    let pwi = peer.index();
                    if ptt == tt && pwi == wi as i32 {
                        return;
                    }
                    peers.push((ptt, pwi));
                });
                if !peers.is_empty() {
                    node_share.insert((tt, wi as i32), peers);
                }
            }
        }

        let tied_wires = wires_by_const_value(chipdb, &interior_rep_of_type);
        let mut class_seeds: FxHashMap<i32, Vec<(usize, i32)>> = FxHashMap::default();
        let mut class_name_map: FxHashMap<i32, String> = FxHashMap::default();
        for tt in 0..num_tile_types {
            if interior_rep_of_type[tt].is_none() {
                continue;
            }
            let bels = chipdb.tile_type_by_index(tt as i32).bels.get();
            for bel in bels {
                let bel_type_id: i32 = bel.bel_type();
                let mut had_output = false;
                for pin in bel.pins.get() {
                    if pin.dir() != 1 {
                        continue;
                    }
                    let wi = pin.wire();
                    if wi < 0 || (wi as usize) >= wires_per_tt[tt] {
                        continue;
                    }
                    let const_value =
                        chipdb.tile_type_by_index(tt as i32).wires.get()[wi as usize].const_value;
                    let seeds = class_seeds.entry(bel_type_id).or_default();
                    match tied_wires.get(&const_value) {
                        Some(tied) => seeds.extend(tied),
                        None => seeds.push((tt, wi)),
                    }
                    had_output = true;
                }
                if had_output {
                    class_name_map.entry(bel_type_id).or_insert_with(|| {
                        chipdb
                            .constid_str(bel_type_id)
                            .map(|s| s.to_string())
                            .unwrap_or_else(|| format!("?{}", bel_type_id))
                    });
                }
            }
        }

        let mut pip_raw: Vec<Vec<Option<RawPip>>> = Vec::with_capacity(num_tile_types);
        for (tt, &rep) in interior_rep_of_type.iter().enumerate() {
            let Some(rep_tile) = rep else {
                pip_raw.push(Vec::new());
                continue;
            };
            let (rep_x, rep_y) = chipdb.tile_xy(rep_tile);
            let pips = chipdb.tile_type_by_index(tt as i32).pips.get();
            let mut data = Vec::with_capacity(pips.len());
            for (pip_idx, pip) in pips.iter().enumerate() {
                let src: i32 = unsafe { read_packed!(*pip, src_wire) };
                let dst_wi: i32 = unsafe { read_packed!(*pip, dst_wire) };
                if dst_wi < 0 {
                    data.push(None);
                    continue;
                }
                let pid = PipId::new(rep_tile, pip_idx as i32);
                let cost = default_pip_cost(ctx, pid).max(1) as i64;
                let dst_wire = WireId::new(rep_tile, dst_wi);
                let mut max_span: i64 = 0;
                chipdb.node_wires_cb(dst_wire, |peer| {
                    let (px, py) = chipdb.tile_xy(peer.tile());
                    let s = ((px - rep_x).abs() + (py - rep_y).abs()) as i64;
                    if s > max_span {
                        max_span = s;
                    }
                });
                data.push((src >= 0).then_some(RawPip {
                    orig_cost: cost,
                    span: max_span.max(1),
                    src_wire: src,
                }));
            }
            pip_raw.push(data);
        }

        // The sqrt(span) wire-RC term keeps long-span pips from looking almost free to A*;
        // router and lookahead share these costs, so g and h stay in the same units.
        let mut cheapest_span1_pip_cost: i64 = i64::MAX;
        for raw in &pip_raw {
            for pip in raw.iter().flatten() {
                if pip.span != 1 {
                    continue;
                }
                if pip.orig_cost < cheapest_span1_pip_cost {
                    cheapest_span1_pip_cost = pip.orig_cost;
                }
            }
        }
        if cheapest_span1_pip_cost == i64::MAX {
            cheapest_span1_pip_cost = 1;
        }
        eprintln!(
            "Lookahead pip-cost model: cost = {}*sqrt(span) + orig_delay/span",
            cheapest_span1_pip_cost,
        );

        let mut pip_costs: Vec<Vec<i64>> = Vec::with_capacity(num_tile_types);
        let mut pip_rate_data: Vec<Vec<Option<RatedPip>>> = Vec::with_capacity(num_tile_types);
        for raw in &pip_raw {
            let mut costs: Vec<i64> = Vec::with_capacity(raw.len());
            let mut rated: Vec<Option<RatedPip>> = Vec::with_capacity(raw.len());
            for pip in raw {
                let Some(&RawPip {
                    orig_cost,
                    span,
                    src_wire,
                }) = pip.as_ref()
                else {
                    costs.push(1);
                    rated.push(None);
                    continue;
                };
                let wire_rc =
                    (cheapest_span1_pip_cost as f64 * (span as f64).sqrt()).floor() as i64;
                let amort_mux = orig_cost / span;
                let new_cost = (wire_rc + amort_mux).max(1);
                costs.push(new_cost);
                rated.push(Some(RatedPip {
                    cost: new_cost,
                    span,
                    src_wire,
                }));
            }
            pip_costs.push(costs);
            pip_rate_data.push(rated);
        }

        let mut bel_types: Vec<i32> = class_seeds.keys().copied().collect();
        bel_types.sort();
        let mut rates: Vec<(i64, i64)> = Vec::with_capacity(bel_types.len());
        let mut class_of_bel_type: FxHashMap<i32, LookaheadClass> = FxHashMap::default();
        let mut class_names: Vec<String> = Vec::with_capacity(bel_types.len());
        let mut reachable_per_class: Vec<Vec<Vec<bool>>> = Vec::with_capacity(bel_types.len());

        for (cls_idx, &bel_type) in bel_types.iter().enumerate() {
            let cls = cls_idx as LookaheadClass;
            class_of_bel_type.insert(bel_type, cls);
            let name = class_name_map[&bel_type].clone();

            let mut reach_bits: Vec<Vec<bool>> = (0..num_tile_types)
                .map(|tt| vec![false; wires_per_tt[tt]])
                .collect();
            let mut queue: Vec<(usize, i32)> = Vec::new();
            for &(tt, wi) in &class_seeds[&bel_type] {
                if (wi as usize) < reach_bits[tt].len() && !reach_bits[tt][wi as usize] {
                    reach_bits[tt][wi as usize] = true;
                    queue.push((tt, wi));
                }
            }
            while let Some((tt, wi)) = queue.pop() {
                let adj = &adj_per_tt[tt];
                if (wi as usize) < adj.len() {
                    for &dst in &adj[wi as usize] {
                        let du = dst as usize;
                        if du < reach_bits[tt].len() && !reach_bits[tt][du] {
                            reach_bits[tt][du] = true;
                            queue.push((tt, dst));
                        }
                    }
                }
                if let Some(peers) = node_share.get(&(tt, wi)) {
                    for &(ptt, pwi) in peers {
                        let pu = pwi as usize;
                        if pu < reach_bits[ptt].len() && !reach_bits[ptt][pu] {
                            reach_bits[ptt][pu] = true;
                            queue.push((ptt, pwi));
                        }
                    }
                }
            }

            let mut best_num: i64 = i64::MAX;
            let mut best_den: i64 = 1;
            let mut pips_in_class = 0usize;
            for tt in 0..num_tile_types {
                for &RatedPip {
                    cost,
                    span,
                    src_wire,
                } in pip_rate_data[tt].iter().flatten()
                {
                    let su = src_wire as usize;
                    if su >= reach_bits[tt].len() || !reach_bits[tt][su] {
                        continue;
                    }
                    pips_in_class += 1;
                    if cost.saturating_mul(best_den) < best_num.saturating_mul(span) {
                        best_num = cost;
                        best_den = span;
                    }
                }
            }
            if best_num == i64::MAX {
                best_num = 1;
                best_den = 1;
            }
            eprintln!(
                "Lookahead class {} ({}): {} reachable pips, rate = {}/{} ≈ {:.3}/tile",
                cls,
                name,
                pips_in_class,
                best_num,
                best_den,
                best_num as f64 / best_den as f64,
            );
            rates.push((best_num, best_den));
            class_names.push(name);
            reachable_per_class.push(reach_bits);
        }

        let mut default_class: LookaheadClass = 0;
        if !rates.is_empty() {
            let mut best = rates[0];
            for (i, &r) in rates.iter().enumerate() {
                if r.0.saturating_mul(best.1) < best.0.saturating_mul(r.1) {
                    best = r;
                    default_class = i as LookaheadClass;
                }
            }
        }

        if rates.is_empty() {
            // A chipdb with no BELs gets one rate-1 class that reaches every wire.
            rates.push((1, 1));
            class_names.push("DEFAULT".into());
            reachable_per_class.push(
                (0..num_tile_types)
                    .map(|tt| vec![true; wires_per_tt[tt]])
                    .collect(),
            );
        }

        eprintln!(
            "Lookahead: {} driver classes, default={} ({})",
            rates.len(),
            default_class,
            class_names[default_class as usize],
        );

        Self {
            rates,
            class_of_bel_type,
            default_class,
            class_names,
            reachable: reachable_per_class,
            pip_costs,
        }
    }

    /// The pip cost the heuristic is measured in; pips outside the table cost 1.
    #[inline]
    pub fn pip_cost(&self, chipdb: &ChipDb, pip: PipId) -> DelayT {
        let tt = chipdb.tile_type_index(pip.tile()) as usize;
        let pi = pip.index() as usize;
        match self.pip_costs.get(tt).and_then(|v| v.get(pi)) {
            Some(&c) => c.clamp(1, DelayT::MAX as i64) as DelayT,
            None => 1,
        }
    }

    /// `None` should become [`UNKNOWN_CLASS`], not `default_class`: the default's
    /// reachable set belongs to one driver type and is no superset of the others.
    pub fn class_for_bel_type(&self, bel_type: i32) -> Option<LookaheadClass> {
        self.class_of_bel_type.get(&bel_type).copied()
    }

    pub fn default_class(&self) -> LookaheadClass {
        self.default_class
    }

    pub fn class_name(&self, class: LookaheadClass) -> &str {
        self.class_names
            .get(class as usize)
            .map(|s| s.as_str())
            .unwrap_or("?")
    }

    #[inline]
    pub fn is_reachable(&self, chipdb: &ChipDb, wire: WireId, class: LookaheadClass) -> bool {
        let cls = class as usize;
        let Some(per_tt) = self.reachable.get(cls) else {
            return true;
        };
        let tt = chipdb.tile_type_index(wire.tile()) as usize;
        let Some(bits) = per_tt.get(tt) else {
            return true;
        };
        let wi = wire.index() as usize;
        bits.get(wi).copied().unwrap_or(false)
    }

    /// Admissible lower bound from `src` to `dst` for a `class` driver; an unknown
    /// class uses the loosest rate, admissible for every driver.
    pub fn estimate_delay(
        &self,
        chipdb: &ChipDb,
        src: WireId,
        dst: WireId,
        class: LookaheadClass,
    ) -> DelayT {
        let (sx, sy) = chipdb.tile_xy(src.tile());
        let (dxt, dyt) = chipdb.tile_xy(dst.tile());
        let manhattan = ((dxt - sx).abs() + (dyt - sy).abs()) as i64;
        let idx = if (class as usize) < self.rates.len() {
            class as usize
        } else {
            self.default_class as usize
        };
        let (num, den) = self.rates[idx];
        let h = manhattan.saturating_mul(num) / den.max(1);
        h.clamp(0, DelayT::MAX as i64) as DelayT
    }
}
