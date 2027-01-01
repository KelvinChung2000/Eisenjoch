//! The search for one gap: the path with the fewest new pips that keeps what is fixed.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::hash::Hash;

use rustc_hash::FxHashMap;

use super::both_ends::{cheapest_path, PathCosts};
use super::configuration::{ConfigBit, PipConfiguration};
use super::ledger::{Demand, Demands, Driver, Ledger};
use super::{Gap, GapFailure, GapStarts, Obstacle, MAX_PATHS};
use crate::chipdb::{DeviceMap, DeviceSet, NodeId, PipId, RoutingGraph, WireId};
use crate::common::DelayT;
use crate::context::Context;
use crate::netlist::NetId;
use crate::router::search::astar::PathCost;

const NEW_PIP_COST: DelayT = 64;
const MAX_CONFLICT_COST: DelayT = DelayT::MAX / 2;

/// A gap on canonical wires.
pub(super) struct Task {
    pub(super) net: NetId,
    /// The index of its [`Origin`].
    origin: usize,
    end: WireId,
}

/// Where the gaps of one net that name the same starts leave from.
struct Origin {
    net: NetId,
    starts: DeviceSet<WireId>,
    /// The starts and the wires that they hang from. A path into one of them closes a loop.
    upstream: DeviceSet<WireId>,
}

/// The gaps, and everything that no path can change.
pub(super) struct Fixed<'a> {
    ctx: &'a Context,
    configuration: &'a PipConfiguration<'a>,
    pub(super) tasks: Vec<Task>,
    origins: Vec<Origin>,
    /// The net of each gap end, and of each start of a gap that has no other.
    ends: DeviceMap<WireId, NetId>,
    /// The bound pip into each node of a net with a gap.
    held: FxHashMap<NetId, DeviceMap<WireId, PipId>>,
    /// The gaps of each net.
    pub(super) of_net: FxHashMap<NetId, Vec<usize>>,
}

impl<'a> Fixed<'a> {
    pub(super) fn new(
        ctx: &'a Context,
        gaps: &[Gap],
        configuration: &'a PipConfiguration<'a>,
    ) -> Self {
        let chipdb = ctx.chipdb();
        let mut held: FxHashMap<NetId, DeviceMap<WireId, PipId>> = FxHashMap::default();
        for gap in gaps {
            held.entry(gap.net).or_insert_with(|| {
                let bound = ctx.net(gap.net).wires().values();
                bound
                    .filter_map(|binding| binding.pip)
                    .map(|pip| (chipdb.pip_dst_wire(pip), pip))
                    .collect()
            });
        }
        let mut origins: Vec<Origin> = Vec::new();
        let mut known: FxHashMap<(NetId, WireId, &[WireId]), usize> = FxHashMap::default();
        let tasks: Vec<Task> = gaps
            .iter()
            .map(|gap| {
                let net = gap.net;
                let GapStarts { first, rest } = &gap.starts;
                let origin = *known.entry((net, *first, rest)).or_insert_with(|| {
                    let starts = gap.starts.iter().map(|wire| chipdb.canonical_wire(wire));
                    origins.push(Origin {
                        net,
                        starts: starts.collect(),
                        upstream: DeviceSet::default(),
                    });
                    origins.len() - 1
                });
                let end = chipdb.canonical_wire(gap.end);
                Task { net, origin, end }
            })
            .collect();
        let mut of_net: FxHashMap<NetId, Vec<usize>> = FxHashMap::default();
        for (index, task) in tasks.iter().enumerate() {
            of_net.entry(task.net).or_default().push(index);
        }
        let mut ends = DeviceMap::default();
        for task in &tasks {
            let starts = &origins[task.origin].starts;
            let only_start = starts.iter().filter(|_| starts.len() == 1);
            for &wire in std::iter::once(&task.end).chain(only_start) {
                ends.entry(wire).or_insert(task.net);
            }
        }
        let upstream = upstream_wires(ctx, &tasks, &origins, &held);
        for (origin, upstream) in origins.iter_mut().zip(upstream) {
            origin.upstream = upstream;
        }
        Self {
            ctx,
            configuration,
            tasks,
            origins,
            ends,
            held,
            of_net,
        }
    }

    fn held_pip(&self, net: NetId, wire: WireId) -> Option<PipId> {
        self.held[&net].get(&wire).copied()
    }

    /// What keeps `task` off `wire`, whichever pip leads there.
    fn wire_obstacle(&self, task: &Task, wire: WireId) -> Option<Obstacle> {
        let bound = self.ctx.wire_binding(wire).map(|(net, _)| net);
        let owner = bound.or_else(|| self.ends.get(&wire).copied());
        let origin = &self.origins[task.origin];
        let net = match owner {
            Some(net) if net != task.net => net,
            _ if origin.upstream.contains(&wire) && !origin.starts.contains(&wire) => task.net,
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
        let drivers = path.drivers.iter().copied();
        drivers
            .filter(|&(_, driver)| driver.pip.is_some())
            .filter(|&(wire, driver)| !self.is_used(gap, wire, driver, demands))
            .count()
    }

    /// Whether the net has the pip of `driver` into `wire` without `gap`.
    fn is_used(&self, gap: usize, wire: WireId, driver: Driver, demands: &Demands) -> bool {
        self.held_pip(driver.net, wire) == driver.pip
            || demands.drivers.is_shared(gap, wire, driver)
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

/// For each origin, its starts and the wires that they hang from, through bound pips and
/// through the gaps of the net.
fn upstream_wires(
    ctx: &Context,
    tasks: &[Task],
    origins: &[Origin],
    held: &FxHashMap<NetId, DeviceMap<WireId, PipId>>,
) -> Vec<DeviceSet<WireId>> {
    let source = |net: NetId, wire: WireId| {
        let pip = held[&net].get(&wire)?;
        Some(ctx.chipdb().pip_src_wire(*pip))
    };
    let mut entered_by: FxHashMap<(NetId, WireId), Vec<usize>> = FxHashMap::default();
    for task in tasks {
        let mut wire = task.end;
        let mut seen = DeviceSet::default();
        while !origins[task.origin].starts.contains(&wire) && seen.insert(wire) {
            let Some(above) = source(task.net, wire) else {
                let entered = entered_by.entry((task.net, wire)).or_default();
                entered.push(task.origin);
                break;
            };
            wire = above;
        }
    }
    let upstream_of = |origin: &Origin| {
        let mut upstream = origin.starts.clone();
        let mut waiting: Vec<WireId> = origin.starts.iter().copied().collect();
        while let Some(wire) = waiting.pop() {
            let entered = entered_by.get(&(origin.net, wire)).into_iter().flatten();
            let above = entered
                .flat_map(|&index| &origins[index].starts)
                .copied()
                .chain(source(origin.net, wire));
            waiting.extend(above.filter(|&above| upstream.insert(above)));
        }
        upstream
    };
    origins.iter().map(upstream_of).collect()
}

/// What a search makes of the design.
#[derive(Clone, Copy)]
pub(super) enum Space {
    /// Nothing is bound and every pip is available.
    EmptyDevice,
    /// A step costs more for each other gap that it conflicts with, in new pips, and more still
    /// where gaps conflicted before.
    Negotiable { rival_cost: f64, history_cost: f64 },
    /// The paths of the other gaps are fixed.
    BesideOthers,
    /// Nothing is in conflict, but the pips of the own net still cost nothing.
    OwnNet,
}

/// One search for a gap.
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

    fn starts(&self) -> &DeviceSet<WireId> {
        &self.fixed.origins[self.task().origin].starts
    }

    fn graph(&self) -> &RoutingGraph {
        self.fixed.ctx.chipdb().routing_graph()
    }

    fn run(&self) -> Option<(PathCost, Vec<PipId>)> {
        let task = self.task();
        let starts = self.starts();
        if starts.contains(&task.end) {
            return Some((0, Vec::new()));
        }
        let graph = self.graph();
        let starts = starts.iter().map(|&wire| graph.node(wire));
        cheapest_path(graph, starts, graph.node(task.end), self)
    }

    fn driver(&self, pip: Option<PipId>) -> Driver {
        let net = self.task().net;
        Driver { net, pip }
    }

    /// What the other gaps add to the cost of a step. `None` when they keep the gap off.
    fn conflict_cost(&self, conflict: &Conflict) -> Option<DelayT> {
        match self.space {
            Space::EmptyDevice | Space::OwnNet => Some(0),
            Space::BesideOthers => conflict.rivals.is_empty().then_some(0),
            Space::Negotiable {
                rival_cost,
                history_cost,
            } => {
                let history = conflict.history * history_cost;
                let pips = conflict.rivals.len() as f64 * rival_cost * (1.0 + history) + history;
                Some(((pips * f64::from(NEW_PIP_COST)) as DelayT).min(MAX_CONFLICT_COST))
            }
        }
    }
}

/// What the other gaps hold against one step of a path.
#[derive(Default)]
struct Conflict {
    /// Each rival once. Two pips into one node differ in the node and in several bits.
    rivals: Vec<usize>,
    history: f64,
}

impl Conflict {
    fn add<K, D>(&mut self, ledger: &Ledger<K, D>, gap: usize, resource: K, demand: D)
    where
        K: Copy + Eq + Hash,
        D: Demand,
    {
        self.history += ledger.history(resource);
        for rival in ledger.rivals(gap, resource, demand) {
            if !self.rivals.contains(&rival) {
                self.rivals.push(rival);
            }
        }
    }
}

impl PathCosts for Search<'_> {
    fn start_cost(&self, node: NodeId) -> Option<PathCost> {
        let wire = self.graph().wire(node);
        if !self.starts().contains(&wire) || self.is_blocked(node) {
            return None;
        }
        let mut conflict = Conflict::default();
        conflict.add(&self.demands.drivers, self.gap, wire, self.driver(None));
        self.conflict_cost(&conflict).map(PathCost::from)
    }

    fn is_blocked(&self, node: NodeId) -> bool {
        let wire = self.graph().wire(node);
        !matches!(self.space, Space::EmptyDevice)
            && self.fixed.wire_obstacle(self.task(), wire).is_some()
    }

    fn pip_cost(&self, pip: PipId, driven: NodeId) -> Option<PathCost> {
        let &Self {
            fixed,
            demands,
            gap,
            ..
        } = self;
        if self.bans.contains(&pip) {
            return None;
        }
        if matches!(self.space, Space::EmptyDevice) {
            let is_usable = fixed.configuration.can_configure(pip);
            return is_usable.then_some(NEW_PIP_COST.into());
        }
        let (task, wire) = (self.task(), self.graph().wire(driven));
        if fixed.held_pip(task.net, wire) != Some(pip)
            && (!fixed.configuration.can_configure(pip)
                || fixed.pip_obstacle(task, wire, pip).is_some())
        {
            return None;
        }
        let driver = self.driver(Some(pip));
        let own_cost = match fixed.is_used(gap, wire, driver, demands) {
            true => 0,
            false => NEW_PIP_COST,
        };
        let mut conflict = Conflict::default();
        conflict.add(&demands.drivers, gap, wire, driver);
        for (bit, value) in fixed.configuration.bits(pip) {
            conflict.add(&demands.bits, gap, bit, value);
        }
        let cost = own_cost.saturating_add(self.conflict_cost(&conflict)?);
        Some(PathCost::from(cost))
    }
}
