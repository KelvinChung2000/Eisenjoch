use std::collections::{HashMap, HashSet};
use std::ops::Add;
use std::sync::Arc;

use super::logic::Logic;
use super::model::{
    same_address, Clock, Collision, MemoryModel, Read, ReadRegister, SyncRead, Write, ALWAYS,
};
use crate::description::memory::{
    Batch, ClockEdge, MemoryCell, MemoryShape, PortGroup, PortVariant, ReadDuringWrite, ReadKind,
    RegisterValue, ResetGate, Shown, SyncOutput,
};
use crate::description::{Cells, DescriptionError};
use crate::ffi::Api;
use crate::passes::pins::Literal;
use crate::target::{AddedLogic, LutLibrary, Resources, TargetCosts};
use crate::view::ResetKind;
use crate::wiring::Bit;

/// A way to hold a memory in cells of one kind.
#[derive(Clone, Debug)]
pub(super) struct Plan<'t, 'm> {
    pub(super) cell: &'t MemoryCell,
    pub(super) shape: &'t MemoryShape,
    /// Whether the writes wait one cycle, so that a read finds the old value.
    pub(super) delays_writes: bool,
    pub(super) writes: Vec<WritePlan<'t>>,
    pub(super) reads: Vec<ReadPlan>,
    /// The level of each shared clock pin.
    pub(super) shared_clocks: Vec<Option<Literal<'m>>>,
    pub(super) geometry: Geometry,
    /// The number of times that all cells exist, so that there are enough read ports.
    pub(super) copies: usize,
    cost: PlanCost,
}

impl Plan<'_, '_> {
    pub(super) fn resources(&self) -> Resources {
        self.shape.footprint.of_cells(self.cost.cells)
    }
}

/// The area of a plan. Among equal areas, fewer cells and ports need fewer wires.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
struct PlanCost {
    sites: f64,
    cells: usize,
    ports: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct PortChoice {
    pub(super) group: usize,
    variant: usize,
}

impl PortChoice {
    /// A port of a group that nothing uses.
    pub(super) fn unused(cell: &MemoryCell, group: usize) -> Self {
        assert!(!cell.groups[group].variants.is_empty());
        Self { group, variant: 0 }
    }

    pub(super) fn of(self, cell: &MemoryCell) -> (&PortGroup, &PortVariant) {
        let group = &cell.groups[self.group];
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
pub(super) struct ReadPlan {
    pub(super) port: PortChoice,
    pub(super) shares: Option<usize>,
    /// How a synchronous port makes the read. An asynchronous port has none.
    pub(super) synchronous: Option<Emulation>,
}

/// What logic has to add to a synchronous read port.
#[derive(Clone, Debug, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag adds its own logic to the port, and a port can need several"
)]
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
    fn logic(&self, memory: &MemoryModel<'_>) -> AddedLogic {
        let choice = AddedLogic::choice(memory.width);
        let flag = AddedLogic::registers(1);
        let word = AddedLogic::registers(memory.width);
        let bypass = AddedLogic::comparison(memory.address_bits()) + flag + word + choice;
        let gate = AddedLogic {
            gates: 1,
            ..AddedLogic::default()
        };
        let parts = [
            (self.enable, flag + word + choice),
            (self.start, flag + choice),
            (self.reset, flag + choice),
            (self.reset_rank, gate),
        ];
        let parts = parts
            .into_iter()
            .filter_map(|(is_used, logic)| is_used.then_some(logic));
        let bypasses = self.bypasses.iter().map(|_| bypass);
        parts.chain(bypasses).fold(AddedLogic::default(), Add::add)
    }
}

/// How the lanes and the rows of a memory lie in the columns of a cell array.
#[derive(Clone, Debug)]
pub(super) struct Geometry {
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

/// The ports that are assigned so far, with the logic that they need.
#[derive(Clone)]
struct Partial<'t, 'm> {
    cell: &'t MemoryCell,
    delays_writes: bool,
    writes: Vec<WritePlan<'t>>,
    reads: Vec<ReadPlan>,
    shared_clocks: Vec<Option<Literal<'m>>>,
    /// The ports of each group that writes use, and those that only read.
    written: Vec<usize>,
    read: Vec<usize>,
    logic: AddedLogic,
}

type Key<'m> = (
    Vec<(PortChoice, bool, bool)>,
    Vec<Option<Literal<'m>>>,
    Vec<usize>,
);

pub(super) struct Search<'a, 't, 'm> {
    pub(super) cells: &'t Cells,
    pub(super) batches: &'a [(&'t Batch, f64)],
    pub(super) costs: &'a Arc<dyn TargetCosts>,
    pub(super) luts: &'a LutLibrary,
    pub(super) memory: &'a MemoryModel<'m>,
    pub(super) logic: &'a mut Logic<'m>,
    /// What the cells can take.
    pub(super) free: Resources,
    /// Whether a way to hold the memory needed more.
    pub(super) lacks_resources: bool,
}

impl<'t, 'm> Search<'_, 't, 'm> {
    /// The cheapest way to hold the memory in cells for less than `limit`. A cell that
    /// costs more than another way is not read.
    pub(super) fn cheapest(
        &mut self,
        api: &'static Api,
        limit: f64,
    ) -> Result<Option<Plan<'t, 'm>>, DescriptionError> {
        let outranked = self.outranked();
        let mut cheapest: Option<Plan<'t, 'm>> = None;
        for (batch, least) in self.batches {
            let limit = cheapest.as_ref().map_or(limit, |plan| plan.cost.sites);
            if *least >= limit {
                break;
            }
            let cells = self.cells.read(batch, api, self.costs)?.iter();
            let has_contents = self.memory.contents.is_some();
            for cell in cells.filter(|cell| cell.contents.is_some() || !has_contents) {
                for delays_writes in [false, true] {
                    if delays_writes && !self.can_delay_writes() {
                        continue;
                    }
                    for partial in self.assign(cell, delays_writes, &outranked) {
                        let Some(plan) = self.complete(partial) else {
                            continue;
                        };
                        let is_better = match &cheapest {
                            Some(cheapest) => plan.cost < cheapest.cost,
                            None => plan.cost.sites < limit,
                        };
                        if is_better {
                            cheapest = Some(plan);
                        }
                    }
                }
            }
        }
        Ok(cheapest)
    }

    /// The LUT sites of the memory in registers, which take only one write clock, or in
    /// logic if nothing writes it.
    pub(super) fn sites_in_registers(&self) -> Option<f64> {
        if !self.memory.has_one_write_clock() {
            return None;
        }
        let MemoryModel { depth, width, .. } = *self.memory;
        let reads = self.memory.reads.iter();
        let read = reads.map(|read| self.registers_behind(read));
        let read = read.fold(AddedLogic::default(), Add::add);
        if let (Some(contents), []) = (&self.memory.contents, self.memory.writes.as_slice()) {
            let table = f64::from(contents.area_in_luts(self.luts));
            return Some(table * self.memory.reads.len() as f64 + self.costs.added_logic(read));
        }
        let writes = AddedLogic::choice(depth * width * (self.memory.writes.len() - 1));
        let words = AddedLogic::registers(depth * width) + writes + self.rows(depth);
        Some(self.costs.added_logic(words + read))
    }

    /// Whether the device has enough LUT sites for the memory in registers.
    pub(super) fn fits_in_registers(&self) -> bool {
        let all = self.costs.capacity().sites().0 as f64;
        self.sites_in_registers().is_some_and(|sites| sites <= all)
    }

    /// The decoder in front of each row and the muxes behind them.
    fn rows(&self, rows: usize) -> AddedLogic {
        let enables = self.memory.writes.iter().map(|write| distinct(write).len());
        let inputs = rows.next_power_of_two().trailing_zeros() as usize;
        AddedLogic {
            gates: rows * inputs * enables.sum::<usize>(),
            choices: (rows - 1) * self.memory.width * self.memory.reads.len(),
            registers: 0,
        }
    }

    /// The register of a synchronous read around words that are always visible, with the
    /// choice of each new value.
    fn registers_behind(&self, read: &Read<'_>) -> AddedLogic {
        let Some(read) = &read.synchronous else {
            return AddedLogic::default();
        };
        let address = self.memory.address_bits();
        if read.register == ReadRegister::Address {
            return AddedLogic::registers(address);
        }
        let new = AddedLogic::comparison(address) + AddedLogic::choice(self.memory.width);
        let collisions = read.collisions.iter();
        let new = collisions
            .filter(|collision| **collision == Collision::New)
            .map(|_| new);
        new.fold(AddedLogic::registers(self.memory.width), Add::add)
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
        let groups = cell.groups.len();
        let mut partials = vec![Partial {
            cell,
            delays_writes,
            writes: Vec::new(),
            reads: Vec::new(),
            shared_clocks: vec![None; cell.shared_clocks],
            written: vec![0; groups],
            read: vec![0; groups],
            logic: match delays_writes {
                true => self.delays(),
                false => AddedLogic::default(),
            },
        }];
        for (write, outranks) in self.memory.writes.iter().zip(outranked) {
            let extended = partials
                .iter()
                .flat_map(|partial| self.write_ports(partial, write, outranks));
            partials = reduced(extended.collect());
        }
        for read in 0..self.memory.reads.len() {
            let mut extended = Vec::new();
            for partial in &partials {
                self.read_ports(partial, read, &mut extended);
            }
            partials = reduced(extended);
        }
        partials
    }

    /// The registers in front of the writes.
    fn delays(&self) -> AddedLogic {
        let word = self.memory.width + self.memory.address_bits();
        let writes = self.memory.writes.iter();
        let registers = writes.map(|write| word + distinct(write).len());
        AddedLogic::registers(registers.sum())
    }

    fn write_ports(
        &self,
        partial: &Partial<'t, 'm>,
        write: &Write<'m>,
        outranks: &[usize],
    ) -> Vec<Partial<'t, 'm>> {
        let mut extended = Vec::new();
        for (port, group, variant) in ports(partial.cell) {
            let is_free = partial.written[port.group] < group.ports.len();
            if !group.writes() || !is_free {
                continue;
            }
            let mut partial = partial.clone();
            if !partial.takes_clock(variant, &write.clock) {
                continue;
            }
            let comparison = AddedLogic::comparison(self.memory.address_bits());
            let comparisons = outranks.iter().map(|_| comparison);
            partial.logic = comparisons.fold(partial.logic, Add::add);
            partial.written[port.group] += 1;
            partial.writes.push(WritePlan {
                port,
                variant,
                shared_with: None,
                is_uniform: false,
                outranks: outranks.to_vec(),
            });
            extended.push(partial);
        }
        extended
    }

    fn read_ports(
        &mut self,
        partial: &Partial<'t, 'm>,
        at: usize,
        extended: &mut Vec<Partial<'t, 'm>>,
    ) {
        let read = &self.memory.reads[at];
        for (port, group, variant) in ports(partial.cell) {
            let is_free = partial.written[port.group] < group.ports.len();
            let Some(kind) = variant.read.filter(|_| is_free) else {
                continue;
            };
            let output = kind.output();
            let mut partial = partial.clone();
            let synchronous = match output {
                None if partial.delays_writes => continue,
                None => None,
                Some(output) => {
                    let Some(read) = &read.synchronous else {
                        continue;
                    };
                    if !partial.takes_clock(variant, &read.pins.clock) {
                        continue;
                    }
                    let emulation = self.emulation(&partial, port, output, read, None);
                    let Some(emulation) = emulation else {
                        continue;
                    };
                    Some(emulation)
                }
            };
            partial.logic = partial.logic + self.read_logic(at, synchronous.as_ref());
            partial.read[port.group] += 1;
            partial.reads.push(ReadPlan {
                port,
                shares: None,
                synchronous,
            });
            extended.push(partial);
        }
        if partial.delays_writes {
            return;
        }
        for (shared, write) in self.memory.writes.iter().enumerate() {
            let WritePlan { port, variant, .. } = partial.writes[shared];
            let is_free = partial.writes[shared].shared_with.is_none();
            let Some(kind) = variant.read.filter(|_| is_free) else {
                continue;
            };
            let mut partial = partial.clone();
            let synchronous = match kind {
                ReadKind::Synchronous(output) => {
                    let Some(read) = &read.synchronous else {
                        continue;
                    };
                    if read.pins.clock != write.clock
                        || !same_address(&read.address, &write.address)
                    {
                        continue;
                    }
                    let emulation = self.emulation(&partial, port, output, read, Some(shared));
                    let Some(emulation) = emulation else {
                        continue;
                    };
                    partial.writes[shared].is_uniform =
                        self.needs_uniform_enable(output, read, write);
                    Some(emulation)
                }
                ReadKind::Asynchronous => {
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
            partial.logic = partial.logic + self.read_logic(at, synchronous.as_ref());
            partial.reads.push(ReadPlan {
                port,
                shares: Some(shared),
                synchronous,
            });
            extended.push(partial);
        }
    }

    /// The logic behind a synchronous port, or behind one that is not.
    fn read_logic(&self, at: usize, synchronous: Option<&Emulation>) -> AddedLogic {
        match synchronous {
            Some(emulation) => emulation.logic(self.memory),
            None => self.registers_behind(&self.memory.reads[at]),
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
        output: SyncOutput,
        read: &SyncRead<'m>,
        write: &Write<'m>,
    ) -> bool {
        matches!(
            output.during_write,
            ReadDuringWrite::NoChange | ReadDuringWrite::NewOnly
        ) && !self.write_excludes_read(write, read)
    }

    /// What logic adds to a synchronous port, or `None` if logic cannot make up for it.
    fn emulation(
        &mut self,
        partial: &Partial<'t, 'm>,
        port: PortChoice,
        output: SyncOutput,
        read: &SyncRead<'m>,
        shared: Option<usize>,
    ) -> Option<Emulation> {
        let mut emulation = Emulation::default();
        let is_enabled = read.pins.enable == ALWAYS;
        let pins = &partial.cell.groups[port.group].ports[0];
        let has_read_enable = pins.read.as_ref().is_some_and(|read| read.enable.is_some());
        let mut can_stop_clock = pins.enable.is_some();
        for (at, write) in self.memory.writes.iter().enumerate() {
            let source = read.collisions[at];
            let is_shown = partial.delays_writes || !self.is_hidden(read, at);
            if shared == Some(at) {
                match output.during_write {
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
            let wanted = match partial.delays_writes {
                true => Collision::New,
                false => source,
            };
            match (wanted, partial.writes[at].variant.shown[port.group]) {
                (Collision::Undefined, _) | (Collision::Old, Shown::Old) => {}
                (Collision::Old, _) => return None,
                (Collision::New, Shown::New) if is_shown => {}
                (Collision::New, _) => emulation.bypasses.push(at),
            }
        }
        if !is_enabled {
            emulation.enables_clock = can_stop_clock;
            emulation.enable = !can_stop_clock && !has_read_enable;
        }
        if !emulation.enable {
            self.emulate_resets(&mut emulation, output, has_read_enable, read, shared);
        }
        Some(emulation)
    }

    /// An emulated enable has registers that start and reset by themselves.
    fn emulate_resets(
        &mut self,
        emulation: &mut Emulation,
        output: SyncOutput,
        has_read_enable: bool,
        read: &SyncRead<'m>,
        shared: Option<usize>,
    ) {
        let pins = &read.pins;
        emulation.start = match output.start {
            RegisterValue::Undefined => pins.start.iter().any(Option::is_some),
            RegisterValue::Zero => pins.start.contains(&Some(true)),
            RegisterValue::Any => false,
        };
        let holds_output =
            has_read_enable && output.during_write == ReadDuringWrite::NoChange && shared.is_some();
        let reset = match &pins.reset {
            Some(reset) if reset.kind == ResetKind::Synchronous => reset,
            other => {
                emulation.enables_clock &= !holds_output;
                emulation.reset = other.is_some();
                return;
            }
        };
        let fitting = output.reset.filter(|own| match own.value {
            RegisterValue::Undefined => false,
            RegisterValue::Zero => !reset.values.contains(&true),
            RegisterValue::Any => true,
        });
        let Some(own) = fitting else {
            emulation.reset = true;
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
            ResetGate::PortEnable if !emulation.enables_clock => {}
            ResetGate::PortEnable if has_read_enable => emulation.enables_clock = false,
            ResetGate::PortEnable | ResetGate::ReadEnable => emulation.reset_rank = true,
        }
    }

    /// The shape with the least cost, if the free resources suffice for one.
    fn complete(&mut self, partial: Partial<'t, 'm>) -> Option<Plan<'t, 'm>> {
        let cell = partial.cell;
        let groups = (cell.groups.iter()).zip(partial.written.iter().zip(&partial.read));
        let copies = groups.map(|(group, (written, read))| match read {
            0 => 1,
            read => read.div_ceil(group.ports.len() - written),
        });
        let copies = copies.max().unwrap_or(1);
        let capacity = self.costs.capacity();
        let shapes = cell.shapes.iter().map(|shape| {
            let geometry = self.geometry(shape, &partial.writes);
            let logic = partial.logic + self.rows(geometry.rows);
            let cells = geometry.columns * copies;
            let sites = cells as f64 * shape.footprint.sites(capacity);
            let cost = PlanCost {
                sites: sites + self.costs.added_logic(logic),
                cells,
                ports: partial.writes.len() + partial.read.iter().sum::<usize>(),
            };
            (shape, geometry, cost)
        });
        let (fitting, others): (Vec<_>, Vec<_>) = shapes
            .partition(|(shape, _, cost)| shape.footprint.of_cells(cost.cells).fit_in(self.free));
        self.lacks_resources |= !others.is_empty();
        let cheapest = fitting
            .into_iter()
            .min_by(|(.., left), (.., right)| left.partial_cmp(right).expect("a cost is a number"));
        let (shape, geometry, cost) = cheapest?;
        Some(Plan {
            cell,
            shape,
            delays_writes: partial.delays_writes,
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
    fn geometry(&self, shape: &MemoryShape, plans: &[WritePlan<'_>]) -> Geometry {
        let unit = shape.width as usize;
        let byte = shape.lane as usize;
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
        let rows = self.memory.depth.div_ceil(1 << shape.address_bits);
        let columns = (rows * lanes.len()).div_ceil(unit);
        Geometry {
            lanes,
            rows,
            columns,
            unit,
        }
    }
}

fn distinct<'m>(write: &Write<'m>) -> HashSet<Bit<'m>> {
    write.enable.iter().copied().collect()
}

fn ports(cell: &MemoryCell) -> impl Iterator<Item = (PortChoice, &PortGroup, &PortVariant)> {
    let groups = cell.groups.iter().enumerate();
    groups.flat_map(|(at, group)| {
        let variants = group.variants.iter().enumerate();
        variants.map(move |(variant, port)| (PortChoice { group: at, variant }, group, port))
    })
}

/// The level that a clock pin needs.
pub(super) fn pin_level<'m>(clock: &Clock<'m>, edge: ClockEdge) -> Literal<'m> {
    match edge {
        ClockEdge::Rising => clock.literal,
        ClockEdge::Falling => clock.literal.negated(),
    }
}

impl<'m> Partial<'_, 'm> {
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

    fn costs_at_most(&self, other: &Self) -> bool {
        self.logic.is_at_most(other.logic)
    }

    fn key(&self) -> Key<'m> {
        let writes = self.writes.iter();
        let writes = writes.map(|plan| (plan.port, plan.shared_with.is_some(), plan.is_uniform));
        (
            writes.collect(),
            self.shared_clocks.clone(),
            self.read.clone(),
        )
    }
}

fn reduced<'t, 'm>(partials: Vec<Partial<'t, 'm>>) -> Vec<Partial<'t, 'm>> {
    let mut known: HashMap<Key<'m>, Vec<usize>> = HashMap::new();
    let mut kept: Vec<Partial<'t, 'm>> = Vec::new();
    for partial in partials {
        let others = known.entry(partial.key()).or_default();
        if others
            .iter()
            .any(|other| kept[*other].costs_at_most(&partial))
        {
            continue;
        }
        if let Some(other) = others
            .iter()
            .find(|other| partial.costs_at_most(&kept[**other]))
        {
            kept[*other] = partial;
        } else {
            others.push(kept.len());
            kept.push(partial);
        }
    }
    kept
}
