//! Routing-cost lookahead per driver-BEL class: a BFS from each class's output pins
//! gives its reachable wires and its cheapest cost per tile of advance, so
//! `manhattan × rate` is an admissible estimate for nets of that class.

use crate::chipdb::{ChipDb, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::read_packed;
use rustc_hash::FxHashMap;
use std::collections::BTreeMap;

use super::astar::default_pip_cost;

pub type LookaheadClass = u32;

/// No class known: no reachability gating, and the loosest-rate class for h.
pub const UNKNOWN_CLASS: LookaheadClass = LookaheadClass::MAX;

const LONGLINE_REACH_TILES: i32 = 13;
const OUTPUT_PIN: i32 = 1;

/// A wire of a tile type: the type's index and the wire's index in it.
type TypeWire = (usize, i32);

/// For each tile type, whether each of its wires is in a class's reachability closure.
type Reach = Vec<Vec<bool>>;

/// A cost per tile as a `(num, den)` rational, so floor division stays admissible.
type Rate = (i64, i64);

/// A pip of a tile type's representative tile. `span` is the diameter of the node it drives.
struct TypePip {
    cost: i64,
    span: i64,
    src_wire: i32,
}

/// The routing of one representative tile per tile type.
struct TypeFabric<'a> {
    chipdb: &'a ChipDb,
    /// The first tile of each type a long line's reach inside the device edge, else the first.
    rep_of_type: Vec<Option<i32>>,
    /// `[tile_type][src_wire]`: the wires its pips drive.
    downhill: Vec<Vec<Vec<i32>>>,
    /// The other wires on the node of a representative's wire.
    node_peers: FxHashMap<TypeWire, Vec<TypeWire>>,
}

impl<'a> TypeFabric<'a> {
    fn new(chipdb: &'a ChipDb) -> Self {
        let mut fabric = Self {
            chipdb,
            rep_of_type: representative_tiles(chipdb),
            downhill: Vec::with_capacity(chipdb.num_tile_types()),
            node_peers: FxHashMap::default(),
        };
        for tile_type in 0..chipdb.num_tile_types() {
            let wires = chipdb.wire_constants_of_type(tile_type as i32).len();
            let mut downhill = vec![Vec::new(); wires];
            for pip in chipdb.pips_of_type(tile_type as i32) {
                let src: i32 = unsafe { read_packed!(*pip, src_wire) };
                let dst: i32 = unsafe { read_packed!(*pip, dst_wire) };
                if src >= 0 && (src as usize) < downhill.len() && dst >= 0 {
                    downhill[src as usize].push(dst);
                }
            }
            fabric.downhill.push(downhill);
            fabric.add_node_peers(tile_type);
        }
        fabric
    }

    fn add_node_peers(&mut self, tile_type: usize) {
        let Some(rep) = self.rep_of_type[tile_type] else {
            return;
        };
        for wire in 0..self.downhill[tile_type].len() as i32 {
            let mut peers: Vec<TypeWire> = Vec::new();
            self.chipdb.node_wires_cb(WireId::new(rep, wire), |peer| {
                let peer_type = self.chipdb.tile_type_index(peer.tile()) as usize;
                if (peer_type, peer.index()) != (tile_type, wire) {
                    peers.push((peer_type, peer.index()));
                }
            });
            if !peers.is_empty() {
                self.node_peers.insert((tile_type, wire), peers);
            }
        }
    }

    fn represented_types(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.rep_of_type.len()).filter(|&tile_type| self.rep_of_type[tile_type].is_some())
    }

    fn wires_by_const_value(&self) -> FxHashMap<i32, Vec<TypeWire>> {
        let mut tied: FxHashMap<i32, Vec<TypeWire>> = FxHashMap::default();
        for tile_type in self.represented_types() {
            let constants = self.chipdb.wire_constants_of_type(tile_type as i32);
            for (index, const_value) in constants.enumerate() {
                if const_value != 0 {
                    let wires = tied.entry(const_value).or_default();
                    wires.push((tile_type, index as i32));
                }
            }
        }
        tied
    }

    /// The wires each BEL type drives. A BEL that drives a constant wire drives every wire tied
    /// to the same value.
    fn class_seeds(&self) -> BTreeMap<i32, Vec<TypeWire>> {
        let tied_wires = self.wires_by_const_value();
        let mut class_seeds: BTreeMap<i32, Vec<TypeWire>> = BTreeMap::new();
        for tile_type in self.represented_types() {
            let tile_type_index = tile_type as i32;
            let constants: Vec<i32> = self
                .chipdb
                .wire_constants_of_type(tile_type_index)
                .collect();
            for bel in self.chipdb.bels_of_type(tile_type_index) {
                for pin in bel.pins.get() {
                    let wire = pin.wire();
                    if pin.dir() != OUTPUT_PIN || wire < 0 || (wire as usize) >= constants.len() {
                        continue;
                    }
                    let const_value = constants[wire as usize];
                    let seeds = class_seeds.entry(bel.bel_type()).or_default();
                    match tied_wires.get(&const_value) {
                        Some(tied) => seeds.extend(tied),
                        None => seeds.push((tile_type, wire)),
                    }
                }
            }
        }
        class_seeds
    }

    fn uniform_reach(&self, reached: bool) -> Reach {
        self.downhill
            .iter()
            .map(|wires| vec![reached; wires.len()])
            .collect()
    }

    fn reach_from(&self, seeds: &[TypeWire]) -> Reach {
        let mut reach = self.uniform_reach(false);
        let mut queue: Vec<TypeWire> = Vec::new();
        let mut visit = |queue: &mut Vec<TypeWire>, (tile_type, wire): TypeWire| match reach
            [tile_type]
            .get_mut(wire as usize)
        {
            Some(reached) if !*reached => {
                *reached = true;
                queue.push((tile_type, wire));
            }
            _ => {}
        };
        for &seed in seeds {
            visit(&mut queue, seed);
        }
        while let Some((tile_type, wire)) = queue.pop() {
            for &dst in &self.downhill[tile_type][wire as usize] {
                visit(&mut queue, (tile_type, dst));
            }
            for &peer in self
                .node_peers
                .get(&(tile_type, wire))
                .into_iter()
                .flatten()
            {
                visit(&mut queue, peer);
            }
        }
        reach
    }

    /// The pips of each tile type under the [`Lookahead::pip_costs`] formula, `None` for a pip
    /// with no valid source or destination wire.
    fn rated_pips(&self, ctx: &Context) -> Vec<Vec<Option<TypePip>>> {
        let mut pips: Vec<Vec<Option<TypePip>>> = (0..self.rep_of_type.len())
            .map(|tile_type| self.delay_costed_pips(ctx, tile_type))
            .collect();
        let base = pips
            .iter()
            .flatten()
            .flatten()
            .filter(|pip| pip.span == 1)
            .map(|pip| pip.cost)
            .min()
            .unwrap_or(1);
        log::info!("Lookahead pip-cost model: cost = {base}*sqrt(span) + orig_delay/span");
        for pip in pips.iter_mut().flatten().flatten() {
            let wire_rc = (base as f64 * (pip.span as f64).sqrt()).floor() as i64;
            pip.cost = (wire_rc + pip.cost / pip.span).max(1);
        }
        pips
    }

    fn delay_costed_pips(&self, ctx: &Context, tile_type: usize) -> Vec<Option<TypePip>> {
        let chipdb = self.chipdb;
        let Some(rep) = self.rep_of_type[tile_type] else {
            return Vec::new();
        };
        let (rep_x, rep_y) = chipdb.tile_xy(rep);
        let pips = chipdb.pips_of_type(tile_type as i32);
        let costed = pips.iter().enumerate().map(|(index, pip)| {
            let src_wire: i32 = unsafe { read_packed!(*pip, src_wire) };
            let dst_wire: i32 = unsafe { read_packed!(*pip, dst_wire) };
            if src_wire < 0 || dst_wire < 0 {
                return None;
            }
            let mut span: i64 = 1;
            chipdb.node_wires_cb(WireId::new(rep, dst_wire), |peer| {
                let (x, y) = chipdb.tile_xy(peer.tile());
                span = span.max(i64::from((x - rep_x).abs() + (y - rep_y).abs()));
            });
            let cost = default_pip_cost(ctx, PipId::new(rep, index as i32));
            Some(TypePip {
                cost: i64::from(cost.max(1)),
                span,
                src_wire,
            })
        });
        costed.collect()
    }
}

fn representative_tiles(chipdb: &ChipDb) -> Vec<Option<i32>> {
    let (w, h) = (chipdb.width(), chipdb.height());
    let is_interior = |tile: i32| {
        let (x, y) = chipdb.tile_xy(tile);
        (LONGLINE_REACH_TILES..w - LONGLINE_REACH_TILES).contains(&x)
            && (LONGLINE_REACH_TILES..h - LONGLINE_REACH_TILES).contains(&y)
    };
    let mut rep_of_type: Vec<Option<i32>> = vec![None; chipdb.num_tile_types()];
    for tile in 0..(w * h) {
        let rep = &mut rep_of_type[chipdb.tile_type_index(tile) as usize];
        if rep.is_none_or(|rep| !is_interior(rep) && is_interior(tile)) {
            *rep = Some(tile);
        }
    }
    rep_of_type
}

fn is_cheaper((num, den): Rate, (best_num, best_den): Rate) -> bool {
    num.saturating_mul(best_den) < best_num.saturating_mul(den)
}

pub struct Lookahead {
    /// The cheapest cost per tile of each class.
    rates: Vec<Rate>,
    class_of_bel_type: FxHashMap<i32, LookaheadClass>,
    /// The smallest-rate class, so unknown drivers stay admissible.
    default_class: LookaheadClass,
    reachable: Vec<Reach>,
    /// `[tile_type][pip_idx]` cost `floor(base * sqrt(span)) + floor(orig_delay / span)`,
    /// where `base` is the cheapest span-1 pip's delay and `span` the dst node's diameter. The
    /// `sqrt(span)` term is the wire's RC, without which long pips look almost free to A*.
    pip_costs: Vec<Vec<i64>>,
}

impl Lookahead {
    pub fn build(ctx: &Context) -> Self {
        let chipdb = ctx.chipdb();
        let fabric = TypeFabric::new(chipdb);
        let pips = fabric.rated_pips(ctx);
        let mut rates: Vec<Rate> = Vec::new();
        let mut class_names: Vec<String> = Vec::new();
        let mut class_of_bel_type: FxHashMap<i32, LookaheadClass> = FxHashMap::default();
        let mut reachable: Vec<Reach> = Vec::new();

        for (class, (bel_type, seeds)) in fabric.class_seeds().into_iter().enumerate() {
            let name = chipdb
                .constid_str(bel_type)
                .map_or_else(|| format!("?{bel_type}"), str::to_owned);
            let reach = fabric.reach_from(&seeds);
            let mut rate: Rate = (i64::MAX, 1);
            let mut pips_in_class = 0usize;
            for (pips, reached) in pips.iter().zip(&reach) {
                for pip in pips.iter().flatten() {
                    if reached.get(pip.src_wire as usize) != Some(&true) {
                        continue;
                    }
                    pips_in_class += 1;
                    if is_cheaper((pip.cost, pip.span), rate) {
                        rate = (pip.cost, pip.span);
                    }
                }
            }
            if pips_in_class == 0 {
                rate = (1, 1);
            }
            let (num, den) = rate;
            log::info!(
                "Lookahead class {class} ({name}): {pips_in_class} reachable pips, rate = {num}/{den} ≈ {:.3}/tile",
                num as f64 / den as f64,
            );
            class_of_bel_type.insert(bel_type, class as LookaheadClass);
            rates.push(rate);
            class_names.push(name);
            reachable.push(reach);
        }

        let chipdb_has_no_bels = rates.is_empty();
        if chipdb_has_no_bels {
            rates.push((1, 1));
            class_names.push("DEFAULT".into());
            reachable.push(fabric.uniform_reach(true));
        }
        let mut default_class = 0;
        for (class, &rate) in rates.iter().enumerate() {
            if is_cheaper(rate, rates[default_class]) {
                default_class = class;
            }
        }
        log::info!(
            "Lookahead: {} driver classes, default={default_class} ({})",
            rates.len(),
            class_names[default_class],
        );

        Self {
            rates,
            class_of_bel_type,
            default_class: default_class as LookaheadClass,
            reachable,
            pip_costs: pips
                .iter()
                .map(|pips| {
                    pips.iter()
                        .map(|pip| pip.as_ref().map_or(1, |pip| pip.cost))
                        .collect()
                })
                .collect(),
        }
    }

    /// The pip cost the heuristic is measured in; pips outside the table cost 1.
    #[inline]
    pub fn pip_cost(&self, chipdb: &ChipDb, pip: PipId) -> DelayT {
        let tt = chipdb.tile_type_index(pip.tile()) as usize;
        let pi = pip.index() as usize;
        match self.pip_costs.get(tt).and_then(|v| v.get(pi)) {
            Some(&c) => c.clamp(1, i64::from(DelayT::MAX)) as DelayT,
            None => 1,
        }
    }

    /// `None` should become [`UNKNOWN_CLASS`], not `default_class`: the default's
    /// reachable set belongs to one driver type and is no superset of the others.
    pub fn class_for_bel_type(&self, bel_type: i32) -> Option<LookaheadClass> {
        self.class_of_bel_type.get(&bel_type).copied()
    }

    #[inline]
    pub fn is_reachable(&self, chipdb: &ChipDb, wire: WireId, class: LookaheadClass) -> bool {
        let Some(reach) = self.reachable.get(class as usize) else {
            return true;
        };
        let tile_type = chipdb.tile_type_index(wire.tile()) as usize;
        reach
            .get(tile_type)
            .is_none_or(|wires| wires.get(wire.index() as usize) == Some(&true))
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
        let manhattan = i64::from((dxt - sx).abs() + (dyt - sy).abs());
        let (num, den) = self
            .rates
            .get(class as usize)
            .copied()
            .unwrap_or(self.rates[self.default_class as usize]);
        let h = manhattan.saturating_mul(num) / den.max(1);
        h.clamp(0, i64::from(DelayT::MAX)) as DelayT
    }
}
