use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::ops::Add;
use std::sync::{Arc, Mutex, OnceLock};

use rayon::prelude::*;
use rustc_hash::FxHashMap;
use ruststa::engine::delay::annotate::ArcDelays;
use thiserror::Error;
use zerocopy::FromZeros;

use super::delay_table::{DelayTable, Reach, TableEntry, TableKey, TileOffset};
use super::{NetSink, PS_IN_NS};
use crate::chipdb::{
    ChipDb, NodeId, NodeMap, NodeTimingPod, PipArc, PipId, PipTimingPod, RoutingGraph, TimingClass,
    TimingValue, WireId,
};
use crate::common::DelayT;
use crate::context::{Context, PinWireFault};
use crate::netlist::{CellPin, NetId, NetInfo, PipMap};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, FromZeros)]
pub struct DelayBounds {
    pub early_ps: DelayT,
    pub late_ps: DelayT,
}

impl DelayBounds {
    pub const ZERO: Self = Self {
        early_ps: 0,
        late_ps: 0,
    };

    pub(crate) fn of(value: TimingValue) -> Self {
        Self {
            early_ps: value.fast_min,
            late_ps: value.slow_max,
        }
    }

    pub(crate) fn order(self) -> (DelayT, DelayT) {
        (self.late_ps, self.early_ps)
    }

    pub fn arc_delays(self) -> ArcDelays {
        ArcDelays::uniform(
            f64::from(self.early_ps) * PS_IN_NS,
            f64::from(self.late_ps) * PS_IN_NS,
        )
        .expect("a delay in whole ps is finite")
    }
}

impl Add for DelayBounds {
    type Output = Self;

    fn add(self, other: Self) -> Self {
        Self {
            early_ps: self.early_ps + other.early_ps,
            late_ps: self.late_ps + other.late_ps,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ClasslessPips {
    Reject,
    Notional(DelayBounds),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InterconnectStage {
    Placed,
    Routed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Untabulated {
    NoSample,
    VariesWithSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacedEstimate {
    DelayTable,
    ExactSearch,
}

#[derive(Debug, Error)]
pub enum InterconnectError {
    #[error("chipdb has no speed grade {index}")]
    MissingSpeedGrade { index: usize },
    #[error("pip {pip} names timing class {class}, the speed grade has {classes}")]
    PipClassOutOfRange {
        pip: PipId,
        class: i32,
        classes: usize,
    },
    #[error(
        "pip {pip} drives wire {wire} of node timing class {class}, the speed grade has {classes}"
    )]
    NodeClassOutOfRange {
        pip: PipId,
        wire: WireId,
        class: i32,
        classes: usize,
    },
    #[error("pip class {pip_class} into node class {node_class}: the wire RC term is negative or overflows a delay")]
    WireRcOutOfRange { pip_class: usize, node_class: usize },
    #[error("pip {pip} has no timing class and classless pips are rejected")]
    ClasslessPip { pip: PipId },
    #[error("net '{net}' has no driver")]
    Undriven { net: String },
    #[error("cell '{cell}' is not placed")]
    UnplacedCell { cell: String },
    #[error("BEL of cell '{cell}' has no wire for pin '{port}'")]
    NoPinWire { cell: String, port: String },
    #[error("net '{net}': no timed path reaches pin '{port}' of cell '{cell}'")]
    Unreachable {
        net: String,
        cell: String,
        port: String,
    },
    #[error(
        "net '{net}': the delay table holds no delay for pin '{port}' of cell '{cell}' at offset {offset:?}: {reason:?}"
    )]
    Untabulated {
        net: String,
        cell: String,
        port: String,
        offset: TileOffset,
        reason: Untabulated,
    },
    #[error("net '{net}': pin '{port}' of cell '{cell}' is not routed")]
    Unrouted {
        net: String,
        cell: String,
        port: String,
    },
    #[error(
        "net '{net}': the route to pin '{port}' of cell '{cell}' does not lead back to the driver"
    )]
    BrokenRoute {
        net: String,
        cell: String,
        port: String,
    },
    #[error(
        "net '{net}': the route to pin '{port}' of cell '{cell}' crosses {registers} NextCycle registers, so no single interconnect delay reaches the pin. Time the routed design with StaSession::build at the routed stage."
    )]
    NextCycleCrossing {
        net: String,
        cell: String,
        port: String,
        registers: usize,
    },
}

const MILLIOHM_FEMTOFARAD_PER_PS: u64 = 1_000_000;

/// Upstream himbaechel's pre-route wire RC term `(out_res + res / 2) * cap`, in mOhm and fF.
fn wire_rc(pip: &PipTimingPod, node: &NodeTimingPod) -> Option<DelayBounds> {
    let corner = |out_res: i32, res: i32, cap: i32| {
        let [out_res, res, cap] = [out_res, res, cap].map(u64::try_from);
        let ps = (out_res.ok()? + res.ok()? / 2) * cap.ok()? / MILLIOHM_FEMTOFARAD_PER_PS;
        DelayT::try_from(ps).ok()
    };
    let (out_res, res, cap) = (pip.out_res, node.res, node.cap);
    Some(DelayBounds {
        early_ps: corner(out_res.fast_min, res.fast_min, cap.fast_min)?,
        late_ps: corner(out_res.slow_max, res.slow_max, cap.slow_max)?,
    })
}

/// Per pip class, the pip delay into a wire of no node class, then into each node class.
#[derive(Debug, Clone)]
struct ClassDelays(Vec<Box<[DelayBounds]>>);

impl ClassDelays {
    fn build(pips: &[PipTimingPod], nodes: &[NodeTimingPod]) -> Result<Self, InterconnectError> {
        let row = |(pip_class, pip): (usize, &PipTimingPod)| {
            let int_delay = DelayBounds::of(pip.int_delay);
            let into_nodes = nodes.iter().enumerate().map(|(node_class, node)| {
                wire_rc(pip, node).map(|rc| int_delay + rc).ok_or(
                    InterconnectError::WireRcOutOfRange {
                        pip_class,
                        node_class,
                    },
                )
            });
            std::iter::once(Ok(int_delay))
                .chain(into_nodes)
                .collect::<Result<Box<[_]>, _>>()
        };
        Ok(Self(
            pips.iter().enumerate().map(row).collect::<Result<_, _>>()?,
        ))
    }

    fn delay(&self, pip_class: usize, node_class: i32) -> DelayBounds {
        let slot = usize::try_from(node_class).map_or(0, |class| class + 1);
        self.0[pip_class][slot]
    }
}

#[derive(Debug, Clone)]
pub(super) struct PipDelays {
    classes: ClassDelays,
    classless: ClasslessPips,
}

impl PipDelays {
    fn new(
        chipdb: &ChipDb,
        pips: &[PipTimingPod],
        nodes: &[NodeTimingPod],
        classless: ClasslessPips,
    ) -> Result<Self, InterconnectError> {
        let tile_pips = |tile: i32| {
            (0..chipdb.tile_type(tile).pips.get().len()).map(move |i| PipId::new(tile, i as i32))
        };
        (0..chipdb.num_tiles())
            .into_par_iter()
            .flat_map_iter(tile_pips)
            .try_for_each(|pip| {
                let class = chipdb.pip_timing_index(pip);
                if class >= pips.len() as i32 {
                    return Err(InterconnectError::PipClassOutOfRange {
                        pip,
                        class,
                        classes: pips.len(),
                    });
                }
                let wire = chipdb.pip_dst_wire(pip);
                let node_class = chipdb.wire_timing_index(wire);
                match class >= 0 && node_class >= nodes.len() as i32 {
                    true => Err(InterconnectError::NodeClassOutOfRange {
                        pip,
                        wire,
                        class: node_class,
                        classes: nodes.len(),
                    }),
                    false => Ok(()),
                }
            })?;
        Ok(Self {
            classes: ClassDelays::build(pips, nodes)?,
            classless,
        })
    }

    fn delay(&self, chipdb: &ChipDb, pip: PipId) -> Option<DelayBounds> {
        self.class_delay(chipdb.timing_class(pip))
    }

    fn class_delay(&self, class: TimingClass) -> Option<DelayBounds> {
        match usize::try_from(class.pip) {
            Ok(pip) => Some(self.classes.delay(pip, class.node)),
            Err(_) => match self.classless {
                ClasslessPips::Notional(delay) => Some(delay),
                ClasslessPips::Reject => None,
            },
        }
    }

    /// The delay of every arc, indexed by its class.
    fn arc_delays(&self, graph: &RoutingGraph) -> Vec<Option<DelayBounds>> {
        let classes = graph.timing_classes().iter();
        classes.map(|&class| self.class_delay(class)).collect()
    }

    /// The fastest delay from `source` to every node it reaches.
    pub(super) fn shortest_delays(&self, chipdb: &ChipDb, source: WireId) -> NodeMap<DelayBounds> {
        let graph = chipdb.routing_graph();
        let delays = self.arc_delays(graph);
        let origin = graph.node(source);
        let mut labels = NodeMap::default();
        labels.reset(graph.nodes());
        labels.insert(origin, DelayBounds::ZERO);
        let mut frontier = BinaryHeap::from([Reverse(SearchEntry::new(DelayBounds::ZERO, origin))]);
        while let Some(Reverse(SearchEntry { order, node })) = frontier.pop() {
            let delay = *labels.get(node).expect("a queued node has a label");
            if delay.order() != order {
                continue;
            }
            for arc in graph.downhill(node).flat_map(|arcs| arcs.iter()) {
                let Some(pip_delay) = delays[arc.class.index()] else {
                    continue;
                };
                let through = delay + pip_delay;
                if labels
                    .get(arc.node)
                    .is_none_or(|label| through.order() < label.order())
                {
                    labels.insert(arc.node, through);
                    frontier.push(Reverse(SearchEntry::new(through, arc.node)));
                }
            }
        }
        labels
    }

    fn pair_delay(&self, chipdb: &ChipDb, source: WireId, sink: WireId) -> Option<DelayBounds> {
        let graph = chipdb.routing_graph();
        let delays = self.arc_delays(graph);
        let mut forward = Search::new(Direction::Downhill, graph.node(source));
        let mut backward = Search::new(Direction::Uphill, graph.node(sink));
        let mut best: Option<DelayBounds> = None;
        loop {
            let (Some(ahead), Some(behind)) = (forward.next_delay(), backward.next_delay()) else {
                return best;
            };
            if best.is_some_and(|best| (ahead + behind).order() >= best.order()) {
                return best;
            }
            let (expanding, opposite) = match forward.frontier.len() <= backward.frontier.len() {
                true => (&mut forward, &backward),
                false => (&mut backward, &forward),
            };
            expanding.settle_next(graph, &delays, |node, delay| {
                if let Some(&rest) = opposite.labels.get(&node) {
                    let through = delay + rest;
                    if best.is_none_or(|best| through.order() < best.order()) {
                        best = Some(through);
                    }
                }
            });
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Direction {
    Downhill,
    Uphill,
}

struct Search {
    direction: Direction,
    labels: FxHashMap<NodeId, DelayBounds>,
    frontier: BinaryHeap<Reverse<SearchEntry>>,
}

impl Search {
    fn new(direction: Direction, origin: NodeId) -> Self {
        let mut search = Self {
            direction,
            labels: FxHashMap::default(),
            frontier: BinaryHeap::new(),
        };
        search.relax(origin, DelayBounds::ZERO);
        search
    }

    fn relax(&mut self, node: NodeId, delay: DelayBounds) {
        let improves = self
            .labels
            .get(&node)
            .is_none_or(|label| delay.order() < label.order());
        if improves {
            self.labels.insert(node, delay);
            self.frontier.push(Reverse(SearchEntry::new(delay, node)));
        }
    }

    fn next_delay(&mut self) -> Option<DelayBounds> {
        while let Some(Reverse(entry)) = self.frontier.peek() {
            let label = self.labels[&entry.node];
            if label.order() == entry.order {
                return Some(label);
            }
            self.frontier.pop();
        }
        None
    }

    fn settle_next(
        &mut self,
        graph: &RoutingGraph,
        delays: &[Option<DelayBounds>],
        mut reached: impl FnMut(NodeId, DelayBounds),
    ) {
        let Reverse(SearchEntry { node, .. }) = self
            .frontier
            .pop()
            .expect("the expanding side has a frontier");
        let delay = self.labels[&node];
        reached(node, delay);
        let direction = self.direction;
        let mut relax = |arc: PipArc| {
            if let Some(pip_delay) = delays[arc.class.index()] {
                reached(arc.node, delay + pip_delay);
                self.relax(arc.node, delay + pip_delay);
            }
        };
        match direction {
            Direction::Downhill => graph
                .downhill(node)
                .for_each(|arcs| arcs.iter().for_each(&mut relax)),
            Direction::Uphill => graph
                .uphill(node)
                .for_each(|arcs| arcs.iter().for_each(&mut relax)),
        }
    }
}

/// Delays [`PlacedEstimate::ExactSearch`] has found between two wires at one speed grade,
/// `None` where no timed path exists.
#[derive(Debug, Default)]
pub struct SearchedDelays(Mutex<FxHashMap<(ClasslessPips, WireId, WireId), Option<DelayBounds>>>);

impl SearchedDelays {
    fn get_or_search(
        &self,
        chipdb: &ChipDb,
        pips: &PipDelays,
        source: WireId,
        sink: WireId,
    ) -> Option<DelayBounds> {
        let key = (pips.classless, source, sink);
        let pairs = || {
            self.0
                .lock()
                .expect("no thread panics while it holds the pairs")
        };
        let known = pairs().get(&key).copied();
        known.unwrap_or_else(|| {
            let delay = pips.pair_delay(chipdb, source, sink);
            pairs().insert(key, delay);
            delay
        })
    }
}

#[derive(Debug, Clone)]
enum PlacedEstimator {
    Table(OnceLock<DelayTable>),
    Search(Arc<SearchedDelays>),
}

#[derive(Debug, Clone)]
pub struct InterconnectModel {
    pips: PipDelays,
    placed: PlacedEstimator,
}

impl InterconnectModel {
    pub fn new(
        ctx: &Context,
        classless_pips: ClasslessPips,
        placed: PlacedEstimate,
    ) -> Result<Self, InterconnectError> {
        let speed_grade =
            ctx.speed_grade()
                .ok_or_else(|| InterconnectError::MissingSpeedGrade {
                    index: ctx.speed_grade_idx(),
                })?;
        let pips = PipDelays::new(
            ctx.chipdb(),
            speed_grade.pip_classes.get(),
            speed_grade.node_classes.get(),
            classless_pips,
        )?;
        let placed = match placed {
            PlacedEstimate::DelayTable => PlacedEstimator::Table(OnceLock::new()),
            PlacedEstimate::ExactSearch => {
                PlacedEstimator::Search(Arc::clone(ctx.searched_delays()))
            }
        };
        Ok(Self { pips, placed })
    }

    pub fn pip_delay(&self, chipdb: &ChipDb, pip: PipId) -> Option<DelayBounds> {
        self.pips.delay(chipdb, pip)
    }

    /// The delay of every arc, indexed by its class.
    pub(crate) fn arc_delays(&self, chipdb: &ChipDb) -> Vec<Option<DelayBounds>> {
        self.pips.arc_delays(chipdb.routing_graph())
    }

    pub fn delay_table(&self, chipdb: &ChipDb) -> Option<&DelayTable> {
        match &self.placed {
            PlacedEstimator::Table(table) => Some(self.built(table, chipdb)),
            PlacedEstimator::Search(_) => None,
        }
    }

    fn built<'a>(&self, table: &'a OnceLock<DelayTable>, chipdb: &ChipDb) -> &'a DelayTable {
        table.get_or_init(|| DelayTable::build(chipdb, &self.pips))
    }

    /// The fastest placed delay from `source` to every node it reaches.
    pub fn exact_delays_from(&self, chipdb: &ChipDb, source: WireId) -> NodeMap<DelayBounds> {
        self.pips.shortest_delays(chipdb, source)
    }

    pub fn net_delays(
        &self,
        ctx: &Context,
        stage: InterconnectStage,
        net: NetId,
        users: &[u32],
    ) -> Result<Vec<(u32, DelayBounds)>, InterconnectError> {
        let info = ctx.design.net(net);
        let driver = info.driver().ok_or_else(|| InterconnectError::Undriven {
            net: ctx.name_of(info.name).to_owned(),
        })?;
        let source = pin_wire(ctx, driver)?;
        let sinks = users
            .iter()
            .map(|&user| {
                let sink = info.users()[user as usize];
                Ok((user, sink, pin_wire(ctx, sink)?))
            })
            .collect::<Result<Vec<_>, InterconnectError>>()?;
        match (stage, &self.placed) {
            (InterconnectStage::Placed, PlacedEstimator::Search(searched)) => {
                self.estimate(ctx, searched, info, source, &sinks)
            }
            (InterconnectStage::Placed, PlacedEstimator::Table(table)) => {
                look_up(self.built(table, ctx.chipdb()), ctx, info, source, &sinks)
            }
            (InterconnectStage::Routed, _) => sinks
                .iter()
                .map(|&(user, sink, wire)| Ok((user, self.routed(ctx, info, source, sink, wire)?)))
                .collect(),
        }
    }

    /// [`Self::net_delays`] of many nets, in parallel. The delay table is built first, as a
    /// worker that waits for it could run a search that waits for it too.
    pub(super) fn connection_delays(
        &self,
        ctx: &Context,
        stage: InterconnectStage,
        nets: &[(NetId, Vec<u32>)],
    ) -> Result<Vec<(NetSink, DelayBounds)>, InterconnectError> {
        if let (InterconnectStage::Placed, PlacedEstimator::Table(table)) = (stage, &self.placed) {
            self.built(table, ctx.chipdb());
        }
        let per_net = nets
            .par_iter()
            .map(|(net, users)| self.net_delays(ctx, stage, *net, users))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(nets
            .iter()
            .zip(per_net)
            .flat_map(|(&(net, _), delays)| {
                delays
                    .into_iter()
                    .map(move |(user, delay)| (NetSink { net, user }, delay))
            })
            .collect())
    }

    fn estimate(
        &self,
        ctx: &Context,
        searched: &SearchedDelays,
        net: &NetInfo,
        source: WireId,
        sinks: &[(u32, CellPin, WireId)],
    ) -> Result<Vec<(u32, DelayBounds)>, InterconnectError> {
        let delays: Vec<Option<DelayBounds>> = sinks
            .par_iter()
            .map(|&(_, _, wire)| searched.get_or_search(ctx.chipdb(), &self.pips, source, wire))
            .collect();
        sinks
            .iter()
            .zip(delays)
            .map(|(&(user, sink, _), delay)| match delay {
                Some(delay) => Ok((user, delay)),
                None => Err(unreachable(ctx, net, sink)),
            })
            .collect()
    }

    fn routed(
        &self,
        ctx: &Context,
        net: &NetInfo,
        source: WireId,
        sink: CellPin,
        sink_wire: WireId,
    ) -> Result<DelayBounds, InterconnectError> {
        match &route_segments(ctx, net, source, sink, sink_wire)?[..] {
            [pips] => self.segment_delay(ctx.chipdb(), pips),
            segments => Err(InterconnectError::NextCycleCrossing {
                net: ctx.name_of(net.name).to_owned(),
                cell: cell_name(ctx, sink),
                port: ctx.name_of(sink.port).to_owned(),
                registers: segments.len() - 1,
            }),
        }
    }

    /// Routed delay of each segment between the NextCycle registers on the route to `sink`,
    /// driver side first. A crossing's own pips belong to the register, not to a segment.
    pub fn routed_segments(
        &self,
        ctx: &Context,
        sink: NetSink,
    ) -> Result<Vec<DelayBounds>, InterconnectError> {
        let (net, source, pin, wire) = connection(ctx, sink)?;
        route_segments(ctx, net, source, pin, wire)?
            .iter()
            .map(|pips| self.segment_delay(ctx.chipdb(), pips))
            .collect()
    }

    fn segment_delay(
        &self,
        chipdb: &ChipDb,
        pips: &[PipId],
    ) -> Result<DelayBounds, InterconnectError> {
        pips.iter().try_fold(DelayBounds::ZERO, |delay, &pip| {
            Ok(delay
                + self
                    .pips
                    .delay(chipdb, pip)
                    .ok_or(InterconnectError::ClasslessPip { pip })?)
        })
    }
}

/// How many NextCycle registers the route to `sink` crosses.
pub(super) fn next_cycle_registers(
    ctx: &Context,
    sink: NetSink,
) -> Result<usize, InterconnectError> {
    let (net, source, pin, wire) = connection(ctx, sink)?;
    Ok(route_segments(ctx, net, source, pin, wire)?.len() - 1)
}

fn connection(
    ctx: &Context,
    sink: NetSink,
) -> Result<(&NetInfo, WireId, CellPin, WireId), InterconnectError> {
    let net = ctx.design.net(sink.net);
    let driver = net.driver().ok_or_else(|| InterconnectError::Undriven {
        net: ctx.name_of(net.name).to_owned(),
    })?;
    let pin = net.users()[sink.user as usize];
    Ok((net, pin_wire(ctx, driver)?, pin, pin_wire(ctx, pin)?))
}

/// Pips of the routed connection to `sink`, split at each NextCycle crossing, driver side first.
/// The pips into, along and out of NextCycle wires form the crossing and belong to no segment.
fn route_segments(
    ctx: &Context,
    net: &NetInfo,
    source: WireId,
    sink: CellPin,
    sink_wire: WireId,
) -> Result<Vec<Vec<PipId>>, InterconnectError> {
    let chipdb = ctx.chipdb();
    let crossings = chipdb.has_next_cycle_wires();
    let source_node = chipdb.node_id(source);
    let at_source = |wire: WireId| {
        wire == source || (source_node.is_some() && chipdb.node_id(wire) == source_node)
    };
    let error = |unrouted: bool| {
        let (net, cell, port) = (
            ctx.name_of(net.name).to_owned(),
            cell_name(ctx, sink),
            ctx.name_of(sink.port).to_owned(),
        );
        match unrouted {
            true => InterconnectError::Unrouted { net, cell, port },
            false => InterconnectError::BrokenRoute { net, cell, port },
        }
    };
    let mut segments = Vec::new();
    let mut segment = Vec::new();
    let mut wire = sink_wire;
    for hop in 0..=net.wires.len() {
        if at_source(wire) {
            segments.push(segment);
            segments.reverse();
            return Ok(segments);
        }
        let pip = tree_entry(chipdb, net, wire)
            .ok_or_else(|| error(hop == 0))?
            .pip
            .ok_or_else(|| error(false))?;
        let enters = crossings && chipdb.is_next_cycle_wire(chipdb.pip_dst_tile_wire(pip));
        let leaves = crossings && chipdb.is_next_cycle_wire(chipdb.pip_src_tile_wire(pip));
        match (enters, leaves) {
            (false, false) => segment.push(pip),
            (false, true) => segments.push(std::mem::take(&mut segment)),
            (true, _) => {}
        }
        wire = chipdb.pip_src_wire(pip);
    }
    Err(error(false))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct SearchEntry {
    order: (DelayT, DelayT),
    node: NodeId,
}

impl SearchEntry {
    fn new(delay: DelayBounds, node: NodeId) -> Self {
        Self {
            order: delay.order(),
            node,
        }
    }
}

fn look_up(
    table: &DelayTable,
    ctx: &Context,
    net: &NetInfo,
    source: WireId,
    sinks: &[(u32, CellPin, WireId)],
) -> Result<Vec<(u32, DelayBounds)>, InterconnectError> {
    let chipdb = ctx.chipdb();
    sinks
        .iter()
        .map(|&(user, sink, wire)| {
            let key = TableKey::between(chipdb, source, wire);
            let untabulated = |reason| InterconnectError::Untabulated {
                net: ctx.name_of(net.name).to_owned(),
                cell: cell_name(ctx, sink),
                port: ctx.name_of(sink.port).to_owned(),
                offset: key.offset,
                reason,
            };
            match table.get(&key) {
                Some(TableEntry::Sampled {
                    reach: Reach::Delay(delay),
                    ..
                }) => Ok((user, delay)),
                Some(TableEntry::Sampled {
                    reach: Reach::Unreachable,
                    ..
                }) => Err(unreachable(ctx, net, sink)),
                Some(TableEntry::VariesWithSource) => {
                    Err(untabulated(Untabulated::VariesWithSource))
                }
                None => Err(untabulated(Untabulated::NoSample)),
            }
        })
        .collect()
}

fn unreachable(ctx: &Context, net: &NetInfo, sink: CellPin) -> InterconnectError {
    InterconnectError::Unreachable {
        net: ctx.name_of(net.name).to_owned(),
        cell: cell_name(ctx, sink),
        port: ctx.name_of(sink.port).to_owned(),
    }
}

fn tree_entry<'a>(chipdb: &ChipDb, net: &'a NetInfo, wire: WireId) -> Option<&'a PipMap> {
    if let Some(entry) = net.wires.get(&wire) {
        return Some(entry);
    }
    let mut found = None;
    chipdb.node_wires_cb(wire, |peer| {
        if found.is_none() {
            found = net.wires.get(&peer);
        }
    });
    found
}

fn pin_wire(ctx: &Context, pin: CellPin) -> Result<WireId, InterconnectError> {
    ctx.cell_pin_wire(pin).map_err(|fault| match fault {
        PinWireFault::Unplaced => InterconnectError::UnplacedCell {
            cell: cell_name(ctx, pin),
        },
        PinWireFault::NoWire => InterconnectError::NoPinWire {
            cell: cell_name(ctx, pin),
            port: ctx.name_of(pin.port).to_owned(),
        },
    })
}

fn cell_name(ctx: &Context, pin: CellPin) -> String {
    ctx.name_of(ctx.design.cell(pin.cell).name).to_owned()
}
