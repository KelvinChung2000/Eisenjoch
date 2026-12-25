use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::ops::RangeInclusive;

use super::logic::Logic;
use super::model::{
    same_address, Clock, Collision, MemoryModel, OutputReset, SyncRead, Write, ALWAYS,
};
use crate::passes::pins::Literal;
use crate::technology::memory_library::{
    ClockEdge, MemoryCell, PortGroup, PortKind, PortVariant, ReadDuringWrite, ResetGate,
    ResetValue, TransparencyTarget,
};
use crate::technology::{Memories, MemoryCosts};
use crate::view::ResetKind;
use crate::wiring::Bit;

/// A way to hold a memory in cells of one kind.
#[derive(Clone, Debug)]
pub(super) struct Plan<'t, 'm> {
    pub(super) cell: &'t MemoryCell,
    /// Whether the writes wait one cycle, so that a read finds the old value.
    pub(super) delays_writes: bool,
    pub(super) writes: Vec<WritePlan<'t>>,
    pub(super) reads: Vec<ReadPlan<'t>>,
    /// The level of each shared clock pin.
    pub(super) shared_clocks: Vec<Option<Literal<'m>>>,
    pub(super) geometry: Geometry,
    /// The number of times that all cells exist, so that there are enough read ports.
    pub(super) copies: usize,
    pub(super) cost: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PortChoice {
    pub(super) group: usize,
    variant: usize,
}

impl PortChoice {
    /// A port of a group that nothing uses.
    pub(super) fn first(group: usize) -> Self {
        Self { group, variant: 0 }
    }

    pub(super) fn of(self, cell: &MemoryCell) -> (&PortGroup, &PortVariant) {
        let group = &cell.port_groups[self.group];
        (group, &group.variants[self.variant])
    }
}

#[derive(Clone, Debug)]
pub(super) struct WritePlan<'t> {
    pub(super) port: PortChoice,
    pub(super) variant: &'t PortVariant,
    /// The read that uses the same port of the cell.
    pub(super) shared_with: Option<usize>,
    /// Whether all bits of a cell need the same enable.
    is_uniform: bool,
    /// The earlier writes that logic has to hold back.
    pub(super) outranks: Vec<usize>,
}

#[derive(Clone, Debug)]
pub(super) struct ReadPlan<'t> {
    pub(super) port: PortChoice,
    pub(super) variant: &'t PortVariant,
    pub(super) shares: Option<usize>,
    /// How a synchronous port makes the read. An asynchronous port has none.
    pub(super) synchronous: Option<Emulation>,
}

/// What logic has to add to a synchronous read port.
#[derive(Clone, Debug, Default)]
pub(super) struct Emulation {
    pub(super) enable: bool,
    pub(super) start: bool,
    pub(super) reset: bool,
    /// Whether the enable has to include the reset.
    pub(super) reset_rank: bool,
    /// The writes whose data go around the memory.
    pub(super) bypasses: Vec<usize>,
    /// Whether the enable of the read drives the clock enable of the port.
    pub(super) enables_clock: bool,
}

impl Emulation {
    /// The points of `memory_libmap`: one for a gate, two for a flag with a mux and three
    /// for registers in the data path.
    fn score(&self) -> usize {
        3 * self.bypasses.len()
            + 3 * usize::from(self.enable)
            + 2 * usize::from(self.start)
            + 2 * usize::from(self.reset)
            + usize::from(self.reset_rank)
    }
}

/// How the lanes and the rows of a memory lie in the columns of a cell array.
#[derive(Clone, Debug)]
pub(super) struct Geometry {
    /// The index of the width in [`Widths::steps`](crate::technology::memory_library::Widths).
    pub(super) step: usize,
    /// The lanes in the order of the bits of a cell. An unused bit has none.
    lanes: Vec<Option<usize>>,
    pub(super) rows: usize,
    pub(super) columns: usize,
    unit: usize,
}

impl Geometry {
    /// The row and the lane that bit `bit` of cell `column` holds.
    pub(super) fn source(&self, column: usize, bit: usize) -> Option<(usize, usize)> {
        let at = column * self.unit + bit;
        let row = at / self.lanes.len();
        let lane = self.lanes[at % self.lanes.len()].filter(|_| row < self.rows)?;
        Some((row, lane))
    }
}

/// The ports that are assigned so far, with the points for emulation.
#[derive(Clone)]
struct Partial<'t, 'm> {
    writes: Vec<WritePlan<'t>>,
    reads: Vec<ReadPlan<'t>>,
    shared_clocks: Vec<Option<Literal<'m>>>,
    /// The ports of each group that writes use, and those that only read.
    written: Vec<usize>,
    read: Vec<usize>,
    score: usize,
}

type Key<'m> = (
    Vec<(PortChoice, bool, bool)>,
    Vec<Option<Literal<'m>>>,
    Vec<usize>,
    RangeInclusive<usize>,
);

pub(super) struct Search<'a, 't, 'm> {
    pub(super) memories: &'t Memories,
    pub(super) memory: &'a MemoryModel<'m>,
    pub(super) logic: &'a mut Logic<'m>,
}

impl<'t, 'm> Search<'_, 't, 'm> {
    /// The cheapest way to hold the memory in cells.
    pub(super) fn cheapest(&mut self) -> Option<Plan<'t, 'm>> {
        let outranked = self.outranked();
        let mut cheapest: Option<Plan<'t, 'm>> = None;
        for cell in &self.memories.library.cells {
            for delays_writes in [false, true] {
                if delays_writes && !self.can_delay_writes() {
                    continue;
                }
                for partial in self.assign(cell, delays_writes, &outranked) {
                    let plan = self.complete(cell, delays_writes, partial);
                    let is_cheaper = |plan: &Plan<'_, '_>| {
                        (cheapest.as_ref()).is_none_or(|cheapest| plan.cost < cheapest.cost)
                    };
                    if let Some(plan) = plan.filter(is_cheaper) {
                        cheapest = Some(plan);
                    }
                }
            }
        }
        cheapest
    }

    /// What the memory costs in registers.
    pub(super) fn register_cost(&self) -> f64 {
        let bits = self.memory.depth * self.memory.width;
        self.memories.costs.register_bit * bits as f64
    }

    /// The earlier writes that can meet each write.
    fn outranked(&mut self) -> Vec<Vec<usize>> {
        let writes = &self.memory.writes;
        let outranked = (0..writes.len()).map(|later| {
            let earlier = (0..later).filter(|earlier| {
                self.memory.is_ordered
                    && writes[*earlier].clock == writes[later].clock
                    && !self.logic.writes_exclude(&writes[*earlier], &writes[later])
            });
            earlier.collect()
        });
        outranked.collect()
    }

    /// A delay needs one clock for all ports, and helps only a read of old values.
    fn can_delay_writes(&self) -> bool {
        let Some(clock) = self.memory.writes.first().map(|write| write.clock) else {
            return false;
        };
        let reads = self
            .memory
            .reads
            .iter()
            .map(|read| read.synchronous.as_ref());
        let Some(reads) = reads.collect::<Option<Vec<_>>>() else {
            return false;
        };
        self.memory.writes.iter().all(|write| write.clock == clock)
            && reads.iter().all(|read| read.pins.clock == clock)
            && (reads.iter()).any(|read| read.collisions.contains(&Collision::Old))
    }

    /// The assignments of the ports, of which one remains among those that lead to the
    /// same cells.
    fn assign(
        &mut self,
        cell: &'t MemoryCell,
        delays_writes: bool,
        outranked: &[Vec<usize>],
    ) -> Vec<Partial<'t, 'm>> {
        let groups = cell.port_groups.len();
        let mut partials = vec![Partial {
            writes: Vec::new(),
            reads: Vec::new(),
            shared_clocks: vec![None; cell.shared_clocks.len()],
            written: vec![0; groups],
            read: vec![0; groups],
            score: match delays_writes {
                true => 3 * self.memory.writes.len(),
                false => 0,
            },
        }];
        for (write, outranks) in self.memory.writes.iter().zip(outranked) {
            let extended = partials
                .iter()
                .flat_map(|partial| self.write_ports(cell, partial, write, outranks));
            partials = reduced(cell, extended.collect());
        }
        for read in 0..self.memory.reads.len() {
            let mut extended = Vec::new();
            for partial in &partials {
                self.read_ports(cell, delays_writes, partial, read, &mut extended);
            }
            partials = reduced(cell, extended);
        }
        partials
    }

    fn write_ports(
        &self,
        cell: &'t MemoryCell,
        partial: &Partial<'t, 'm>,
        write: &Write<'m>,
        outranks: &[usize],
    ) -> Vec<Partial<'t, 'm>> {
        let mut extended = Vec::new();
        for (port, group, variant) in ports(cell) {
            let is_free = partial.written[port.group] < group.names.len();
            if !group.kind.writes() || !is_free {
                continue;
            }
            let mut partial = partial.clone();
            if !partial.takes_clock(variant, &write.clock) {
                continue;
            }
            let outranks = outranks.iter().copied().filter(|earlier| {
                let loser = partial.writes[*earlier].port.group;
                !variant.priority.contains(&loser)
            });
            let outranks: Vec<_> = outranks.collect();
            partial.score += outranks.len();
            partial.written[port.group] += 1;
            partial.writes.push(WritePlan {
                port,
                variant,
                shared_with: None,
                is_uniform: false,
                outranks,
            });
            extended.push(partial);
        }
        extended
    }

    fn read_ports(
        &mut self,
        cell: &'t MemoryCell,
        delays_writes: bool,
        partial: &Partial<'t, 'm>,
        at: usize,
        extended: &mut Vec<Partial<'t, 'm>>,
    ) {
        let read = &self.memory.reads[at];
        for (port, group, variant) in ports(cell) {
            let is_free = partial.written[port.group] < group.names.len();
            if !group.kind.reads() || !is_free {
                continue;
            }
            let mut partial = partial.clone();
            let synchronous = match group.kind.reads_synchronously() {
                false if delays_writes => continue,
                false => None,
                true => {
                    let Some(read) = &read.synchronous else {
                        continue;
                    };
                    if !partial.takes_clock(variant, &read.pins.clock) {
                        continue;
                    }
                    let emulation =
                        self.emulation(&partial, port, variant, read, None, delays_writes);
                    let Some(emulation) = emulation else {
                        continue;
                    };
                    Some(emulation)
                }
            };
            partial.score += 1 + self.read_score(at, synchronous.as_ref());
            partial.read[port.group] += 1;
            partial.reads.push(ReadPlan {
                port,
                variant,
                shares: None,
                synchronous,
            });
            extended.push(partial);
        }
        if delays_writes {
            return;
        }
        for (shared, write) in self.memory.writes.iter().enumerate() {
            let WritePlan { port, variant, .. } = partial.writes[shared];
            let (group, _) = port.of(cell);
            if partial.writes[shared].shared_with.is_some() || !group.kind.reads() {
                continue;
            }
            let mut partial = partial.clone();
            let synchronous = match group.kind {
                PortKind::SyncReadSyncWrite => {
                    let Some(read) = &read.synchronous else {
                        continue;
                    };
                    if read.pins.clock != write.clock
                        || !same_address(&read.address, &write.address)
                    {
                        continue;
                    }
                    let emulation =
                        self.emulation(&partial, port, variant, read, Some(shared), false);
                    let Some(emulation) = emulation else {
                        continue;
                    };
                    partial.writes[shared].is_uniform =
                        self.needs_uniform_enable(variant, read, write);
                    Some(emulation)
                }
                _ => {
                    let asynchronous = read.asynchronous.as_ref().map(|read| &read.address);
                    let synchronous = read.synchronous.as_ref().map(|read| &read.address);
                    let address = asynchronous.or(synchronous);
                    if !address.is_some_and(|address| same_address(address, &write.address)) {
                        continue;
                    }
                    None
                }
            };
            partial.writes[shared].shared_with = Some(at);
            partial.score += self.read_score(at, synchronous.as_ref());
            partial.reads.push(ReadPlan {
                port,
                variant,
                shares: Some(shared),
                synchronous,
            });
            extended.push(partial);
        }
    }

    /// A port that is synchronous in the source needs a register behind an asynchronous
    /// port, with a bypass for each new value.
    fn read_score(&self, at: usize, synchronous: Option<&Emulation>) -> usize {
        let read = &self.memory.reads[at];
        match (synchronous, &read.asynchronous, &read.synchronous) {
            (Some(emulation), ..) => emulation.score(),
            (None, None, Some(read)) => {
                let new = read.collisions.iter();
                3 * new
                    .filter(|collision| **collision == Collision::New)
                    .count()
            }
            _ => 0,
        }
    }

    /// Whether the read shows new data of the write even where a later write replaces it
    /// in the memory. No port shows data that the memory never holds.
    fn is_hidden(&mut self, read: &SyncRead<'m>, at: usize) -> bool {
        let writes = &self.memory.writes;
        self.memory.is_ordered
            && read.collisions[at] == Collision::New
            && (at + 1..writes.len()).any(|later| {
                writes[at].clock == writes[later].clock
                    && read.collisions[later] != Collision::New
                    && !self.logic.writes_exclude(&writes[at], &writes[later])
            })
    }

    fn write_excludes_read(&mut self, write: &Write<'m>, read: &SyncRead<'m>) -> bool {
        let reads = self.logic.literal(read.pins.enable, true);
        distinct(write).into_iter().all(|enable| {
            let writes = self.logic.literal(enable, true);
            self.logic.exclude(&[writes, reads])
        })
    }

    fn write_implies_read(&mut self, write: &Write<'m>, read: &SyncRead<'m>) -> bool {
        let holds = self.logic.literal(read.pins.enable, true).negated();
        distinct(write).into_iter().all(|enable| {
            let writes = self.logic.literal(enable, true);
            self.logic.exclude(&[writes, holds])
        })
    }

    /// A port that does not read while it writes, or that reads only whole new words,
    /// must not write a part of a word while its output has a use.
    fn needs_uniform_enable(
        &mut self,
        variant: &PortVariant,
        read: &SyncRead<'m>,
        write: &Write<'m>,
    ) -> bool {
        matches!(
            variant.read_during_write,
            ReadDuringWrite::NoChange | ReadDuringWrite::NewOnly
        ) && !self.write_excludes_read(write, read)
    }

    /// What logic adds to a synchronous port, or `None` if logic cannot make up for it.
    fn emulation(
        &mut self,
        partial: &Partial<'t, 'm>,
        port: PortChoice,
        variant: &PortVariant,
        read: &SyncRead<'m>,
        shared: Option<usize>,
        delays_writes: bool,
    ) -> Option<Emulation> {
        let mut emulation = Emulation::default();
        let is_enabled = read.pins.enable == ALWAYS;
        let has_clock_enable = variant.clock.is_some_and(|clock| clock.has_enable);
        let mut can_stop_clock = has_clock_enable;
        for (at, write) in self.memory.writes.iter().enumerate() {
            let source = read.collisions[at];
            let is_shown = delays_writes || !self.is_hidden(read, at);
            if shared == Some(at) {
                match variant.read_during_write {
                    ReadDuringWrite::NoChange => match source {
                        _ if self.write_excludes_read(write, read) => {}
                        Collision::Old => return None,
                        Collision::New => emulation.bypasses.push(at),
                        Collision::Undefined => {}
                    },
                    behaviour => {
                        match (source, behaviour) {
                            (Collision::Undefined, _) | (Collision::Old, ReadDuringWrite::Old) => {}
                            (Collision::New, ReadDuringWrite::New | ReadDuringWrite::NewOnly)
                                if is_shown => {}
                            (Collision::New, _) => emulation.bypasses.push(at),
                            (Collision::Old, _) => return None,
                        }
                        can_stop_clock &= is_enabled || self.write_implies_read(write, read);
                    }
                }
                continue;
            }
            let wanted = match delays_writes {
                true => Collision::New,
                false => source,
            };
            let transparency = partial.writes[at].variant.transparency.iter();
            let mut fitting = transparency.filter(|known| match known.target {
                TransparencyTarget::All => true,
                TransparencyTarget::Group(group) => group == port.group,
            });
            match wanted {
                Collision::Undefined => {}
                Collision::Old if fitting.any(|known| !known.reads_new) => {}
                Collision::Old => return None,
                Collision::New if is_shown && fitting.any(|known| known.reads_new) => {}
                Collision::New => emulation.bypasses.push(at),
            }
        }
        if !is_enabled {
            emulation.enables_clock = can_stop_clock;
            emulation.enable = !can_stop_clock && !variant.read_enable;
        }
        if !emulation.enable {
            self.emulate_resets(&mut emulation, variant, read, shared);
        }
        Some(emulation)
    }

    /// An emulated enable has registers that start and reset by themselves.
    fn emulate_resets(
        &mut self,
        emulation: &mut Emulation,
        variant: &PortVariant,
        read: &SyncRead<'m>,
        shared: Option<usize>,
    ) {
        let pins = &read.pins;
        emulation.start = match variant.initial_read {
            ResetValue::None => pins.start.iter().any(Option::is_some),
            ResetValue::Zero => pins.start.contains(&Some(true)),
            ResetValue::Any | ResetValue::Initial => false,
        };
        let lacks = |value: ResetValue, reset: &OutputReset<'_>| match value {
            ResetValue::None => true,
            ResetValue::Zero => reset.values.contains(&true),
            ResetValue::Any => false,
            ResetValue::Initial => (pins.start.iter().zip(&reset.values))
                .any(|(start, value)| start.is_some_and(|start| start != *value)),
        };
        let holds_output = variant.read_enable
            && variant.read_during_write == ReadDuringWrite::NoChange
            && shared.is_some();
        let reset = match &pins.reset {
            Some(reset) if reset.kind == ResetKind::Synchronous => reset,
            other => {
                emulation.enables_clock &= !holds_output;
                emulation.reset =
                    (other.as_ref()).is_some_and(|reset| lacks(variant.async_reset, reset));
                return;
            }
        };
        let value = variant.sync_reset.map_or(ResetValue::None, |own| own.value);
        emulation.reset = lacks(value, reset);
        let Some(own) = variant.sync_reset.filter(|_| !emulation.reset) else {
            return;
        };
        let resets = self.logic.literal(reset.signal, true);
        if let Some(shared) = shared.filter(|_| own.blocks_write) {
            let write = &self.memory.writes[shared];
            let is_separate = distinct(write).into_iter().all(|enable| {
                let writes = self.logic.literal(enable, true);
                self.logic.exclude(&[writes, resets])
            });
            if !is_separate {
                emulation.reset = true;
                return;
            }
        }
        let holds = self.logic.literal(pins.enable, true).negated();
        if pins.enable == ALWAYS || self.logic.exclude(&[resets, holds]) {
            return;
        }
        match own.gate {
            ResetGate::None => {}
            ResetGate::ClockEnable if !emulation.enables_clock => {}
            ResetGate::ClockEnable if variant.read_enable => emulation.enables_clock = false,
            ResetGate::ClockEnable | ResetGate::ReadEnable => emulation.reset_rank = true,
        }
    }

    fn complete(
        &self,
        cell: &'t MemoryCell,
        delays_writes: bool,
        partial: Partial<'t, 'm>,
    ) -> Option<Plan<'t, 'm>> {
        let copies = (cell.port_groups.iter().zip(&partial.written))
            .zip(&partial.read)
            .map(|((group, written), read)| match read {
                0 => 1,
                read => read.div_ceil(group.names.len() - written),
            });
        let copies = copies.max().unwrap_or(1);
        let steps = partial.steps(cell);
        let geometries = steps.filter_map(|step| {
            let geometry = self.geometry(cell, &partial.writes, step)?;
            let cost = self.cost(cell, &geometry, copies, partial.score);
            Some((geometry, cost))
        });
        let (geometry, cost) = geometries.min_by(|(_, left), (_, right)| left.total_cmp(right))?;
        Some(Plan {
            cell,
            delays_writes,
            writes: partial.writes,
            reads: partial.reads,
            shared_clocks: partial.shared_clocks,
            geometry,
            copies,
            cost,
        })
    }

    /// Lanes with one enable share a byte, and all lanes of a cell that needs a uniform
    /// enable share it.
    fn geometry(
        &self,
        cell: &MemoryCell,
        plans: &[WritePlan<'_>],
        step: usize,
    ) -> Option<Geometry> {
        let unit = cell.widths.steps[step] as usize;
        let byte = cell
            .byte
            .map(|byte| byte as usize)
            .filter(|byte| *byte <= unit);
        let byte = match self.memory.writes.is_empty() {
            true => 1,
            false => byte.unwrap_or(unit),
        };
        let differs = |write: &Write<'_>, lane: usize| write.enable[lane] != write.enable[lane - 1];
        let mut lanes: Vec<Option<usize>> = Vec::new();
        for lane in 0..self.memory.width {
            let writes = || self.memory.writes.iter().zip(plans);
            if lane > 0 && writes().any(|(write, plan)| plan.is_uniform && differs(write, lane)) {
                lanes.resize(lanes.len().next_multiple_of(unit), None);
            } else if lane > 0 && writes().any(|(write, _)| differs(write, lane)) {
                lanes.resize(lanes.len().next_multiple_of(byte), None);
            }
            lanes.push(Some(lane));
        }
        let block = match plans.iter().any(|plan| plan.is_uniform) {
            true => unit,
            false => byte,
        };
        lanes.resize(lanes.len().next_multiple_of(block), None);
        let words = 1_usize.checked_shl(cell.address_bits - step as u32)?;
        let rows = self.memory.depth.div_ceil(words);
        let columns = (rows * lanes.len()).div_ceil(unit);
        Some(Geometry {
            step,
            lanes,
            rows,
            columns,
            unit,
        })
    }

    fn cost(&self, cell: &MemoryCell, geometry: &Geometry, copies: usize, score: usize) -> f64 {
        let MemoryCosts {
            mux_bit,
            write_select,
            emulation,
            ..
        } = self.memories.costs;
        let Geometry {
            rows,
            columns,
            unit,
            ..
        } = *geometry;
        let used = (rows * self.memory.width) as f64 / unit as f64;
        let muxes = (rows - 1) * self.memory.width * self.memory.reads.len();
        let selects = match rows {
            1 => 0,
            rows => {
                let enables = self.memory.writes.iter().map(|write| distinct(write).len());
                rows * enables.sum::<usize>()
            }
        };
        let fixed = (cell.cost - cell.scaled_cost) * (columns * copies) as f64;
        let scaled = cell.scaled_cost * used * copies as f64;
        fixed
            + scaled
            + mux_bit * muxes as f64
            + write_select * selects as f64
            + emulation * score as f64
    }
}

fn distinct<'m>(write: &Write<'m>) -> HashSet<Bit<'m>> {
    write.enable.iter().copied().collect()
}

fn ports(cell: &MemoryCell) -> impl Iterator<Item = (PortChoice, &PortGroup, &PortVariant)> {
    let groups = cell.port_groups.iter().enumerate();
    groups.flat_map(|(at, group)| {
        let variants = group.variants.iter().enumerate();
        variants.map(move |(variant, port)| (PortChoice { group: at, variant }, group, port))
    })
}

/// The level that a clock pin needs. A pin with a free edge takes the clock as it is.
pub(super) fn pin_level<'m>(clock: &Clock<'m>, edge: ClockEdge) -> Literal<'m> {
    match edge {
        ClockEdge::Any | ClockEdge::Rising => clock.literal,
        ClockEdge::Falling => clock.literal.negated(),
    }
}

impl<'t, 'm> Partial<'t, 'm> {
    /// Puts a clock on the pin of a port. A pin that ports share can have one clock.
    fn takes_clock(&mut self, variant: &PortVariant, clock: &Clock<'m>) -> bool {
        let Some(pin) = variant.clock else {
            return true;
        };
        let Some(shared) = pin.shared else {
            return true;
        };
        let level = pin_level(clock, pin.edge);
        *self.shared_clocks[shared].get_or_insert(level) == level
    }

    /// The widths that all used ports have.
    fn steps(&self, cell: &MemoryCell) -> RangeInclusive<usize> {
        let mut steps = 0..=cell.widths.steps.len() - 1;
        let writes = self.writes.iter().map(|write| &write.variant.width.write);
        let reads = self.reads.iter().map(|read| &read.variant.width.read);
        for range in writes.chain(reads) {
            steps = *steps.start().max(range.start())..=*steps.end().min(range.end());
        }
        steps
    }

    fn key(&self, cell: &MemoryCell) -> Key<'m> {
        let writes = self.writes.iter();
        let writes = writes.map(|plan| (plan.port, plan.shared_with.is_some(), plan.is_uniform));
        (
            writes.collect(),
            self.shared_clocks.clone(),
            self.read.clone(),
            self.steps(cell),
        )
    }
}

fn reduced<'t, 'm>(cell: &MemoryCell, partials: Vec<Partial<'t, 'm>>) -> Vec<Partial<'t, 'm>> {
    let mut known: HashMap<Key<'m>, usize> = HashMap::new();
    let mut kept: Vec<Partial<'t, 'm>> = Vec::new();
    for partial in partials {
        match known.entry(partial.key(cell)) {
            Entry::Vacant(entry) => {
                entry.insert(kept.len());
                kept.push(partial);
            }
            Entry::Occupied(entry) => {
                let other = &mut kept[*entry.get()];
                if partial.score < other.score {
                    *other = partial;
                }
            }
        }
    }
    kept
}
