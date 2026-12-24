//! The search for one gap: the path with the fewest new pips that keeps what is fixed.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::hash::Hash;

use rustc_hash::{FxHashMap, FxHashSet};

use super::configuration::{ConfigBit, PipConfiguration};
use super::ledger::{Demand, Demands, Driver, Ledger};
use super::{Gap, GapFailure, Obstacle, MAX_PATHS};
use crate::chipdb::{PipArc, PipId, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::netlist::NetId;
use crate::router::search::astar::{
    uphill_search_to, PathCost, PathCostModel, UphillGoal, VisitBudget,
};

const NEW_PIP_COST: DelayT = 64;
const MAX_CONFLICT_COST: DelayT = DelayT::MAX / 2;

/// A gap on canonical wires.
pub(super) struct Task {
    pub(super) net: NetId,
    starts: FxHashSet<WireId>,
    end: WireId,
    /// The starts and the wires that they hang from. A path into one of them closes a loop.
    upstream: FxHashSet<WireId>,
}

/// The gaps, and everything that no path can change.
pub(super) struct Fixed<'a> {
    ctx: &'a Context,
    configuration: &'a PipConfiguration<'a>,
    pub(super) tasks: Vec<Task>,
    /// The net of each gap end, and of each start of a gap that has no other.
    ends: FxHashMap<WireId, NetId>,
    /// The bound pip into each node of a net with a gap.
    held: FxHashMap<NetId, FxHashMap<WireId, PipId>>,
}

impl<'a> Fixed<'a> {
    pub(super) fn new(
        ctx: &'a Context,
        gaps: &[Gap],
        configuration: &'a PipConfiguration<'a>,
    ) -> Self {
        let chipdb = ctx.chipdb();
        let mut held: FxHashMap<NetId, FxHashMap<WireId, PipId>> = FxHashMap::default();
        for gap in gaps {
            held.entry(gap.net).or_insert_with(|| {
                let bound = ctx.net(gap.net).wires().values();
                bound
                    .filter_map(|binding| binding.pip)
                    .map(|pip| (chipdb.pip_dst_wire(pip), pip))
                    .collect()
            });
        }
        let mut tasks: Vec<Task> = gaps
            .iter()
            .map(|gap| {
                let starts = gap.starts.iter().map(|wire| chipdb.canonical_wire(wire));
                Task {
                    net: gap.net,
                    starts: starts.collect(),
                    end: chipdb.canonical_wire(gap.end),
                    upstream: FxHashSet::default(),
                }
            })
            .collect();
        let mut ends = FxHashMap::default();
        for task in &tasks {
            let only_start = task.starts.iter().filter(|_| task.starts.len() == 1);
            for &wire in std::iter::once(&task.end).chain(only_start) {
                ends.entry(wire).or_insert(task.net);
            }
        }
        for (index, upstream) in upstream_wires(ctx, &tasks, &held).into_iter().enumerate() {
            tasks[index].upstream = upstream;
        }
        Self {
            ctx,
            configuration,
            tasks,
            ends,
            held,
        }
    }

    fn held_pip(&self, net: NetId, wire: WireId) -> Option<PipId> {
        self.held[&net].get(&wire).copied()
    }

    /// What keeps `task` off `wire`, whichever pip leads there.
    fn wire_obstacle(&self, task: &Task, wire: WireId) -> Option<Obstacle> {
        let bound = self.ctx.wire_binding(wire).map(|(net, _)| net);
        let owner = bound.or_else(|| self.ends.get(&wire).copied());
        let net = match owner {
            Some(net) if net != task.net => net,
            _ if task.upstream.contains(&wire) && !task.starts.contains(&wire) => task.net,
            _ => return None,
        };
        Some(Obstacle::Node { wire, net })
    }

    /// What keeps `task` off `pip`, once it can have the node that `pip` drives.
    fn pip_obstacle(&self, task: &Task, wire: WireId, pip: PipId) -> Option<Obstacle> {
        let net = task.net;
        match self.held_pip(net, wire) {
            Some(held) => (held != pip).then_some(Obstacle::Node { wire, net }),
            None if !self.ctx.check_pip_avail(pip) => Some(Obstacle::Pip(pip)),
            None => self.configuration.disagreement(pip).map(Obstacle::Bit),
        }
    }

    /// The best path for `gap` in `space`.
    pub(super) fn find(
        &self,
        gap: usize,
        space: Space,
        demands: &Demands,
    ) -> Result<Path, Unfound> {
        let task = &self.tasks[gap];
        match self.wire_obstacle(task, task.end) {
            Some(_) => Err(Unfound::NoPath),
            None => self.find_consistent(gap, space, demands),
        }
    }

    /// Best-first over sets of banned pips. A path that needs both values of a bit is replaced
    /// by the best path without the one pip and the best without the other.
    fn find_consistent(
        &self,
        gap: usize,
        space: Space,
        demands: &Demands,
    ) -> Result<Path, Unfound> {
        let without = |bans: &[PipId]| {
            Search {
                fixed: self,
                demands,
                gap,
                space,
                bans,
            }
            .run()
        };
        let (score, pips) = without(&[]).ok_or(Unfound::NoPath)?;
        let mut open = BinaryHeap::from([Reverse((score, 0, pips, Vec::new()))]);
        let mut found = 1;
        while let Some(Reverse((_, _, pips, bans))) = open.pop() {
            let clash = match self.path(gap, pips) {
                Ok(path) => return Ok(path),
                Err(clash) => clash,
            };
            if found >= MAX_PATHS {
                return Err(Unfound::GaveUp { bit: clash.bit });
            }
            for ban in clash.pips.into_iter().flatten() {
                let mut bans = bans.clone();
                bans.push(ban);
                if let Some((score, pips)) = without(&bans) {
                    open.push(Reverse((score, found, pips, bans)));
                    found += 1;
                }
            }
        }
        Err(Unfound::NoPath)
    }

    fn path(&self, gap: usize, pips: Vec<PipId>) -> Result<Path, Clash> {
        let mut values: FxHashMap<ConfigBit, (bool, PipId)> = FxHashMap::default();
        for &pip in &pips {
            for (bit, value) in self.configuration.bits(pip) {
                let &mut (held, by) = values.entry(bit).or_insert((value, pip));
                if held != value {
                    let other = (by != pip).then_some(by);
                    let pips = [Some(pip), other];
                    return Err(Clash { bit, pips });
                }
            }
        }
        let chipdb = self.ctx.chipdb();
        let &Task { net, end, .. } = &self.tasks[gap];
        let start = pips.first().map_or(end, |&pip| chipdb.pip_src_wire(pip));
        let mut drivers = vec![(start, Driver { net, pip: None })];
        drivers.extend(pips.iter().map(|&pip| {
            let wire = chipdb.pip_dst_wire(pip);
            let pip = Some(pip);
            (wire, Driver { net, pip })
        }));
        Ok(Path {
            pips,
            drivers,
            bits: values
                .into_iter()
                .map(|(bit, (value, _))| (bit, value))
                .collect(),
        })
    }

    /// The number of pips of `path` that the net does not use without `gap`.
    pub(super) fn new_pips(&self, gap: usize, path: &Path, demands: &Demands) -> usize {
        let net = self.tasks[gap].net;
        (path.pips.iter())
            .filter(|&&pip| !self.is_used(gap, net, pip, demands))
            .count()
    }

    fn is_used(&self, gap: usize, net: NetId, pip: PipId, demands: &Demands) -> bool {
        let wire = self.ctx.chipdb().pip_dst_wire(pip);
        let driver = Driver {
            net,
            pip: Some(pip),
        };
        self.held_pip(net, wire) == Some(pip) || demands.drivers.is_shared(gap, wire, driver)
    }

    /// Why no path for `gap` keeps what is fixed.
    pub(super) fn failure(&self, gap: usize) -> GapFailure {
        let task = &self.tasks[gap];
        if let Some(by) = self.wire_obstacle(task, task.end) {
            return GapFailure::Blocked { by };
        }
        let path = match self.find_consistent(gap, Space::EmptyDevice, &Demands::default()) {
            Ok(path) => path,
            Err(Unfound::NoPath) => return GapFailure::NoPath,
            Err(Unfound::GaveUp { bit }) => return GapFailure::SelfConflict { bit },
        };
        let by = (path.drivers.iter())
            .find_map(|&(wire, Driver { pip, .. })| {
                self.wire_obstacle(task, wire)
                    .or_else(|| self.pip_obstacle(task, wire, pip?))
            })
            .expect("a search finds every path that meets nothing fixed");
        GapFailure::Blocked { by }
    }
}

/// A path from a start of a gap to its end, with what it asks of nodes and bits.
pub(super) struct Path {
    pub(super) pips: Vec<PipId>,
    pub(super) drivers: Vec<(WireId, Driver)>,
    pub(super) bits: Vec<(ConfigBit, bool)>,
}

pub(super) enum Unfound {
    NoPath,
    /// [`MAX_PATHS`] paths need both values of a bit, one of them of `bit`.
    GaveUp {
        bit: ConfigBit,
    },
}

/// Two pips of one path that give `bit` different values, or one pip that gives it both.
struct Clash {
    bit: ConfigBit,
    pips: [Option<PipId>; 2],
}

/// For each task, its starts and the wires that they hang from, through bound pips and through
/// the other gaps of the net.
fn upstream_wires(
    ctx: &Context,
    tasks: &[Task],
    held: &FxHashMap<NetId, FxHashMap<WireId, PipId>>,
) -> Vec<FxHashSet<WireId>> {
    let source = |net: NetId, wire: WireId| {
        let pip = held[&net].get(&wire)?;
        Some(ctx.chipdb().pip_src_wire(*pip))
    };
    let mut entered_by: FxHashMap<(NetId, WireId), Vec<usize>> = FxHashMap::default();
    for (index, task) in tasks.iter().enumerate() {
        let mut wire = task.end;
        let mut seen = FxHashSet::default();
        while !task.starts.contains(&wire) && seen.insert(wire) {
            let Some(above) = source(task.net, wire) else {
                entered_by.entry((task.net, wire)).or_default().push(index);
                break;
            };
            wire = above;
        }
    }
    let upstream_of = |task: &Task| {
        let mut upstream = task.starts.clone();
        let mut waiting: Vec<WireId> = task.starts.iter().copied().collect();
        while let Some(wire) = waiting.pop() {
            let gaps = entered_by.get(&(task.net, wire)).into_iter().flatten();
            let above = gaps
                .flat_map(|&index| &tasks[index].starts)
                .copied()
                .chain(source(task.net, wire));
            waiting.extend(above.filter(|&above| upstream.insert(above)));
        }
        upstream
    };
    tasks.iter().map(upstream_of).collect()
}

/// What a search makes of the design.
#[derive(Clone, Copy)]
pub(super) enum Space {
    /// Nothing is bound and every pip is available.
    EmptyDevice,
    /// A node or bit costs more for each other gap that needs it otherwise, in new pips.
    Negotiable { rival_cost: f64, history_cost: f64 },
    /// The paths of the other gaps are fixed.
    BesideOthers,
}

/// One search for a gap, from its end up to a start.
struct Search<'a> {
    fixed: &'a Fixed<'a>,
    demands: &'a Demands,
    gap: usize,
    space: Space,
    bans: &'a [PipId],
}

impl Search<'_> {
    fn task(&self) -> &Task {
        &self.fixed.tasks[self.gap]
    }

    fn run(&self) -> Option<(PathCost, Vec<PipId>)> {
        let task = self.task();
        if task.starts.contains(&task.end) {
            return Some((0, Vec::new()));
        }
        let is_start =
            |_: &Context, wire| task.starts.contains(&wire).then_some(UphillGoal::Claimed);
        let (ctx, end) = (self.fixed.ctx, task.end);
        let found = uphill_search_to(ctx, self, end, is_start, VisitBudget::Unbounded);
        Some((found.trace.best_score, found.path?))
    }

    fn driver(&self, pip: Option<PipId>) -> Driver {
        let net = self.task().net;
        Driver { net, pip }
    }

    fn driven_wire(&self, pip: PipId) -> WireId {
        self.fixed.ctx.chipdb().pip_dst_wire(pip)
    }

    fn has_rival<K, D>(&self, ledger: &Ledger<K, D>, resource: K, demand: D) -> bool
    where
        K: Copy + Eq + Hash,
        D: Demand,
    {
        let mut rivals = ledger.rivals(self.gap, resource, demand);
        rivals.next().is_some()
    }

    fn conflict_cost<K, D>(&self, ledger: &Ledger<K, D>, resource: K, demand: D) -> DelayT
    where
        K: Copy + Eq + Hash,
        D: Demand,
    {
        let Space::Negotiable {
            rival_cost,
            history_cost,
        } = self.space
        else {
            return 0;
        };
        let rivals = ledger.rivals(self.gap, resource, demand).count();
        let pips = rivals as f64 * rival_cost + ledger.history(resource) * history_cost;
        ((pips * f64::from(NEW_PIP_COST)) as DelayT).min(MAX_CONFLICT_COST)
    }
}

impl PathCostModel for Search<'_> {
    fn pip_cost(&self, _ctx: &Context, arc: &PipArc) -> DelayT {
        if matches!(self.space, Space::EmptyDevice) {
            return NEW_PIP_COST;
        }
        let (fixed, demands, pip) = (self.fixed, self.demands, arc.pip);
        let net = self.task().net;
        let cost = match fixed.is_used(self.gap, net, pip, demands) {
            true => 0,
            false => NEW_PIP_COST,
        };
        let (wire, driver) = (self.driven_wire(pip), self.driver(Some(pip)));
        let of_node = self.conflict_cost(&demands.drivers, wire, driver);
        let bits = fixed.configuration.bits(pip);
        let of_bits = bits.map(|(bit, value)| self.conflict_cost(&demands.bits, bit, value));
        of_bits.fold(cost.saturating_add(of_node), DelayT::saturating_add)
    }

    /// Only a start costs here. Another node costs with the pip into it.
    fn wire_penalty(&self, _ctx: &Context, wire: WireId) -> DelayT {
        match self.task().starts.contains(&wire) {
            true => self.conflict_cost(&self.demands.drivers, wire, self.driver(None)),
            false => 0,
        }
    }

    fn heuristic(&self, _ctx: &Context, _wire: WireId, _dst: WireId) -> PathCost {
        0
    }

    fn is_blocked(&self, _ctx: &Context, wire: WireId) -> bool {
        let is_fixed = || self.fixed.wire_obstacle(self.task(), wire).is_some();
        match self.space {
            Space::EmptyDevice => false,
            Space::Negotiable { .. } => is_fixed(),
            Space::BesideOthers => {
                is_fixed() || self.has_rival(&self.demands.drivers, wire, self.driver(None))
            }
        }
    }

    fn is_pip_blocked(&self, _ctx: &Context, pip: PipId) -> bool {
        if self.bans.contains(&pip) {
            return true;
        }
        let configuration = self.fixed.configuration;
        if matches!(self.space, Space::EmptyDevice) {
            return !configuration.can_configure(pip);
        }
        let (task, wire) = (self.task(), self.driven_wire(pip));
        if self.fixed.held_pip(task.net, wire) == Some(pip) {
            return false;
        }
        if !configuration.can_configure(pip) || self.fixed.pip_obstacle(task, wire, pip).is_some() {
            return true;
        }
        let Demands { drivers, bits } = self.demands;
        matches!(self.space, Space::BesideOthers)
            && (self.has_rival(drivers, wire, self.driver(Some(pip)))
                || (configuration.bits(pip)).any(|(bit, value)| self.has_rival(bits, bit, value)))
    }
}
