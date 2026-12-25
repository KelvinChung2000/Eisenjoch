use std::collections::HashMap;

use num_bigint::BigUint;

use super::model::{address_bit, bits_of, MemoryModel, Targets, Word, Write, ALWAYS, NEVER};
use super::registers::{OutputLogic, Surroundings};
use super::search::{pin_level, Plan, PortChoice};
use crate::cell::{Cell, Declarations, Setting};
use crate::operation::Value;
use crate::passes::nets::Nets;
use crate::passes::pins::Literal;
use crate::rewrite::Rewriter;
use crate::technology::memory_library::{
    ClockEdge, OptionValue, Options, PortVariant, ReadDuringWrite, ResetValue, WidthMode,
};
use crate::view::{Constant, ResetKind};
use crate::wiring::Bit;

/// Makes the cells of a plan.
pub(super) struct Builder<'a, 't, 'm> {
    pub(super) nets: &'a mut Nets<'m>,
    pub(super) rewriter: &'a Rewriter<'m>,
    pub(super) declarations: &'a mut Declarations<'m>,
    pub(super) memory: &'a MemoryModel<'m>,
    pub(super) plan: &'a Plan<'t, 'm>,
}

/// The new bits for bits of the design.
pub(in crate::passes) type Outputs<'m> = HashMap<Bit<'m>, Bit<'m>>;

/// The write and the read of the memory that use a port of a cell.
#[derive(Clone, Copy, Default)]
struct Use {
    write: Option<usize>,
    read: Option<usize>,
}

/// The cells of one copy, which have the same connections but for the data.
struct Column<'m> {
    cell: Cell<'m>,
    /// The first bit of the data of each read among the outputs.
    reads: Vec<(usize, usize)>,
}

fn integer(value: u32) -> Setting {
    Setting::Integer(Constant::new(32, &BigUint::from(value)))
}

fn bits(width: usize, is_set: impl Fn(usize) -> bool) -> Setting {
    let bits = (0..width).filter(|bit| is_set(*bit));
    let value = bits.fold(BigUint::ZERO, |mut value, bit| {
        value.set_bit(bit as u64, true);
        value
    });
    Setting::Integer(Constant::new(width as u32, &value))
}

fn options(prefix: &str, options: &Options) -> impl Iterator<Item = (String, Setting)> {
    let names = options.iter().map(move |(name, value)| {
        let value = match value {
            OptionValue::Integer(value) => integer(*value),
            OptionValue::Text(text) => Setting::Text(text.clone()),
        };
        (format!("{prefix}OPTION_{name}"), value)
    });
    names.collect::<Vec<_>>().into_iter()
}

impl<'m> Builder<'_, '_, 'm> {
    /// Makes the cells with the logic around them, and tells what shows each target.
    pub(super) fn build(mut self, outputs: &mut Outputs<'m>) {
        let mut writes = self.memory.writes.clone();
        let mut logic: Vec<Option<OutputLogic<'m>>> = Vec::new();
        for (read, plan) in self.memory.reads.iter().zip(&self.plan.reads) {
            let mut read_logic = (read.synchronous.as_ref())
                .filter(|_| plan.synchronous.is_some())
                .map(OutputLogic::new);
            if let (Some(logic), Some(read), true) =
                (&mut read_logic, &read.synchronous, self.plan.delays_writes)
            {
                let new = |at: usize| read.collisions[at] == super::model::Collision::New;
                for write in (0..writes.len()).rev().filter(|at| new(*at)) {
                    logic.bypass(&mut self.surroundings(), &writes[write]);
                }
            }
            logic.push(read_logic);
        }
        if self.plan.delays_writes {
            let delayed = writes
                .iter()
                .map(|write| self.surroundings().delayed(write));
            writes = delayed.collect();
        }
        let shown = writes.clone();
        for (winner, plan) in self.plan.writes.iter().enumerate() {
            for loser in &plan.outranks {
                let (losers, winners) = writes.split_at_mut(winner);
                self.surroundings()
                    .outrank(&winners[0], &mut losers[*loser]);
            }
        }
        for (read, logic) in logic.iter_mut().enumerate() {
            if let Some(logic) = logic {
                self.emulate(read, logic, &shown);
            }
        }
        let rows = self.instances(&writes, &logic);
        for ((read, logic), rows) in self.memory.reads.iter().zip(logic).zip(rows) {
            let (data, targets) = match (logic, &read.asynchronous, &read.synchronous) {
                (Some(logic), _, Some(read)) => {
                    let row = self.row_address(&logic.address);
                    let row = match row.is_empty() {
                        true => row,
                        false => logic.registered(&mut self.surroundings(), &row),
                    };
                    let data = self.nets.row(self.rewriter, &rows, &row);
                    (logic.apply(&mut self.surroundings(), data), &read.targets)
                }
                (_, Some(read), _) => {
                    let row = self.row_address(&read.address);
                    (self.nets.row(self.rewriter, &rows, &row), &read.targets)
                }
                (_, None, Some(read)) => {
                    let row = self.row_address(&read.address);
                    let data = self.nets.row(self.rewriter, &rows, &row);
                    let memory = self.memory;
                    (
                        self.surroundings().output_register(memory, read, data),
                        &read.targets,
                    )
                }
                (_, None, None) => unreachable!("a read has a form"),
            };
            record(outputs, targets, &data);
        }
    }

    fn surroundings(&mut self) -> Surroundings<'_, 'm> {
        Surroundings {
            nets: self.nets,
            rewriter: self.rewriter,
            name: &self.memory.name,
        }
    }

    fn emulate(&mut self, read: usize, logic: &mut OutputLogic<'m>, writes: &[Write<'m>]) {
        let Some(emulation) = &self.plan.reads[read].synchronous else {
            return;
        };
        let surroundings = &mut self.surroundings();
        if emulation.enable {
            logic.emulate_enable(surroundings);
        }
        if emulation.reset_rank {
            logic.emulate_rank(surroundings);
        }
        if emulation.start {
            logic.emulate_start(surroundings);
        }
        if emulation.reset {
            logic.emulate_reset(surroundings);
        }
        for write in emulation.bypasses.iter().rev() {
            logic.bypass(surroundings, &writes[*write]);
        }
    }

    /// The address bits that select a row of cells.
    fn row_address(&self, address: &[Bit<'m>]) -> Word<'m> {
        let geometry = &self.plan.geometry;
        let low = self.plan.cell.address_bits as usize - geometry.step;
        let count = geometry.rows.next_power_of_two().trailing_zeros() as usize;
        (low..low + count)
            .map(|at| address_bit(address, at))
            .collect()
    }

    /// The data that each read finds in each row of cells.
    fn instances(
        &mut self,
        writes: &[Write<'m>],
        logic: &[Option<OutputLogic<'m>>],
    ) -> Vec<Vec<Word<'m>>> {
        let geometry = &self.plan.geometry;
        let enables = self.row_enables(writes);
        let empty = vec![vec![NEVER; self.memory.width]; geometry.rows];
        let mut data = vec![empty; self.memory.reads.len()];
        for (copy, uses) in self.uses().into_iter().enumerate() {
            for column in 0..geometry.columns {
                let Column { cell, reads } = self.column(column, &uses, writes, &enables, logic);
                let name = format!("{}.{copy}.{column}", self.memory.name);
                let outputs = self.rewriter.instance(self.declarations, &name, &cell);
                for (read, output) in reads {
                    let width = cell.outputs[output].1 as usize;
                    for (bit, net) in bits_of(outputs[output], width).into_iter().enumerate() {
                        if let Some((row, lane)) = geometry.source(column, bit) {
                            data[read][row][lane] = net;
                        }
                    }
                }
            }
        }
        data
    }

    /// The enables of each write for each row and each lane.
    fn row_enables(&mut self, writes: &[Write<'m>]) -> Vec<Vec<Word<'m>>> {
        let mut enables = Vec::new();
        for write in writes {
            let address = self.row_address(&write.address);
            let rows = (0..self.plan.geometry.rows).map(|row| {
                let selected = self.nets.selects_row(self.rewriter, &address, row);
                let lanes = write.enable.iter();
                lanes
                    .map(|enable| self.nets.every(self.rewriter, &[*enable, selected]))
                    .collect()
            });
            enables.push(rows.collect());
        }
        enables
    }

    /// What uses each port of each group, for each copy. Every copy takes the writes.
    fn uses(&self) -> Vec<Vec<Vec<Use>>> {
        let groups = &self.plan.cell.port_groups;
        let mut copies = vec![vec![Vec::new(); groups.len()]; self.plan.copies];
        for (write, plan) in self.plan.writes.iter().enumerate() {
            for (copy, uses) in copies.iter_mut().enumerate() {
                uses[plan.port.group].push(Use {
                    write: Some(write),
                    read: plan.shared_with.filter(|_| copy == 0),
                });
            }
        }
        for (read, plan) in self.plan.reads.iter().enumerate() {
            if plan.shares.is_some() {
                continue;
            }
            let size = groups[plan.port.group].names.len();
            let mut free = copies.iter_mut().map(|uses| &mut uses[plan.port.group]);
            let free = free.find(|uses| uses.len() < size);
            free.expect("a plan has enough copies").push(Use {
                write: None,
                read: Some(read),
            });
        }
        copies
    }

    fn column(
        &mut self,
        column: usize,
        uses: &[Vec<Use>],
        writes: &[Write<'m>],
        enables: &[Vec<Word<'m>>],
        logic: &[Option<OutputLogic<'m>>],
    ) -> Column<'m> {
        let library = self.plan.cell;
        let mut made = Column {
            cell: Cell {
                module: library.name.clone(),
                inputs: Vec::new(),
                outputs: Vec::new(),
                parameters: options("", &library.options).collect(),
            },
            reads: Vec::new(),
        };
        self.size_parameters(column, &mut made.cell);
        for (clock, level) in library.shared_clocks.iter().zip(&self.plan.shared_clocks) {
            let pin = format!("CLK_{}", clock.name);
            let level = level.map(|level| (level, clock.any_edge));
            let polarity = self.clock_pin(&mut made.cell, pin.clone(), level);
            if clock.any_edge {
                made.cell.parameters.push((format!("{pin}_POL"), polarity));
            }
        }
        for (at, group) in library.port_groups.iter().enumerate() {
            for (index, name) in group.names.iter().enumerate() {
                let used = uses[at].get(index).copied();
                let own = used.unwrap_or_default();
                let mut port = PortBuilder {
                    prefix: format!("PORT_{name}_"),
                    column,
                    writes,
                    enables,
                    logic,
                    own,
                    made: &mut made,
                };
                if group.optional {
                    port.parameter("USED", integer(used.is_some().into()));
                }
                if group.optional_write {
                    port.parameter("RD_USED", integer(own.read.is_some().into()));
                    port.parameter("WR_USED", integer(own.write.is_some().into()));
                }
                port.connect(self, at);
            }
        }
        made
    }

    fn size_parameters(&self, column: usize, cell: &mut Cell<'m>) {
        let library = self.plan.cell;
        let geometry = &self.plan.geometry;
        let steps = &library.widths.steps;
        let mut add = |name: &str, setting| cell.parameters.push((name.to_owned(), setting));
        if library.widths.mode == WidthMode::Global {
            add("WIDTH", integer(steps[geometry.step]));
        }
        let widest = steps[steps.len() - 1] as usize;
        if library.scaled_cost != 0.0 {
            let used = self.used_bits(column);
            add("BITS_USED", bits(widest, |bit| used.contains(&bit)));
        }
        if library.has_contents {
            let words = 1 << (library.address_bits as usize + 1 - steps.len());
            add("INIT", bits(words * widest, |_| false));
        }
    }

    /// The bits of the widest word of a cell that hold a lane. A wide word consists of
    /// the narrow ones at neighbouring addresses.
    fn used_bits(&self, column: usize) -> Vec<usize> {
        let geometry = &self.plan.geometry;
        let steps = &self.plan.cell.widths.steps;
        let address_bits = self.memory.depth.next_power_of_two().trailing_zeros() as usize;
        let wider = &steps[geometry.step..steps.len() - 1];
        let wider = &wider[..wider.len().min(address_bits)];
        let mut starts = vec![0];
        for offset in wider {
            let upper: Vec<_> = starts
                .iter()
                .map(|start| start + *offset as usize)
                .collect();
            starts.extend(upper);
        }
        let unit = 0..steps[geometry.step] as usize;
        let used = unit.filter(|bit| geometry.source(column, *bit).is_some());
        used.flat_map(|bit| starts.iter().map(move |start| start + bit))
            .collect()
    }

    /// Connects a clock pin. An unused pin is low.
    fn clock_pin(
        &mut self,
        cell: &mut Cell<'m>,
        name: String,
        level: Option<(Literal<'m>, bool)>,
    ) -> Setting {
        let (net, rises) = match level {
            None => (self.nets.bit(self.rewriter, NEVER), true),
            Some((level, true)) => (self.nets.bit(self.rewriter, level.bit), level.active),
            Some((level, false)) => (self.nets.literal(self.rewriter, level), true),
        };
        cell.inputs.push((name, net));
        integer(rises.into())
    }
}

/// Puts a read or a write on one port of a cell.
struct PortBuilder<'b, 'm> {
    prefix: String,
    column: usize,
    writes: &'b [Write<'m>],
    enables: &'b [Vec<Word<'m>>],
    logic: &'b [Option<OutputLogic<'m>>],
    own: Use,
    made: &'b mut Column<'m>,
}

impl<'m> PortBuilder<'_, 'm> {
    fn parameter(&mut self, name: &str, setting: Setting) {
        let name = format!("{}{name}", self.prefix);
        self.made.cell.parameters.push((name, setting));
    }

    fn input(&mut self, name: &str, net: Value<'m>) {
        self.made
            .cell
            .inputs
            .push((format!("{}{name}", self.prefix), net));
    }

    fn connect(&mut self, builder: &mut Builder<'_, '_, 'm>, group: usize) {
        let plan = builder.plan;
        let choice = match (self.own.write, self.own.read) {
            (Some(write), _) => plan.writes[write].port,
            (None, Some(read)) => plan.reads[read].port,
            (None, None) => PortChoice::first(group),
        };
        let (group, variant) = choice.of(plan.cell);
        let parameters = options(&self.prefix, &variant.options);
        self.made.cell.parameters.extend(parameters);
        self.clock(builder, variant);
        self.address(builder);
        let steps = &plan.cell.widths.steps;
        let step = |is_used: bool, unused: &usize| match is_used {
            true => plan.geometry.step,
            false => *unused,
        };
        let is_written = self.own.write.is_some();
        let is_read = self.own.read.is_some();
        let (writes, reads) = match variant.width.tied {
            true => (is_written || is_read, is_written || is_read),
            false => (is_written, is_read),
        };
        let write_width = steps[step(writes, variant.width.write.end())];
        let read_width = steps[step(reads, variant.width.read.end())];
        if plan.cell.widths.mode == WidthMode::PerPort {
            if variant.width.tied {
                self.parameter("WIDTH", integer(write_width));
            } else {
                if group.kind.writes() {
                    self.parameter("WR_WIDTH", integer(write_width));
                }
                if group.kind.reads() {
                    self.parameter("RD_WIDTH", integer(read_width));
                }
            }
        }
        if group.kind.writes() {
            self.write(builder, variant, write_width as usize);
        }
        if group.kind.reads_synchronously() {
            self.control(builder, variant, read_width as usize);
        }
        if group.kind.reads() {
            let outputs = &mut self.made.cell.outputs;
            if let Some(read) = self.own.read {
                self.made.reads.push((read, outputs.len()));
            }
            outputs.push((format!("{}RD_DATA", self.prefix), read_width));
        }
    }

    fn clock(&mut self, builder: &mut Builder<'_, '_, 'm>, variant: &PortVariant) {
        let Some(pin) = variant.clock else {
            return;
        };
        let write = self.own.write.map(|write| self.writes[write].clock);
        let read = self.own.read.and_then(|read| self.logic[read].as_ref());
        let clock = write.or(read.map(|logic| logic.pins.clock));
        let is_free = pin.edge == ClockEdge::Any;
        let level = clock.map(|clock| (pin_level(&clock, pin.edge), is_free));
        let name = format!("{}CLK", self.prefix);
        let polarity = builder.clock_pin(&mut self.made.cell, name, level);
        if is_free {
            self.parameter("CLK_POL", polarity);
        }
        if !pin.has_enable {
            return;
        }
        let emulation = self.own.read.and_then(|read| {
            let emulation = builder.plan.reads[read].synchronous.as_ref()?;
            Some((emulation, self.logic[read].as_ref()?))
        });
        let enable = match emulation {
            Some((emulation, logic)) if emulation.enables_clock => {
                let mut enables = vec![logic.pins.enable];
                if variant.read_during_write == ReadDuringWrite::NoChange {
                    let writes = self.own.write.map(|write| &self.writes[write].enable);
                    enables.extend(writes.into_iter().flatten());
                }
                builder.nets.either(builder.rewriter, &enables)
            }
            _ if self.own.write.is_some() || self.own.read.is_some() => ALWAYS,
            _ => NEVER,
        };
        let enable = builder.nets.bit(builder.rewriter, enable);
        self.input("CLK_EN", enable);
    }

    fn address(&mut self, builder: &mut Builder<'_, '_, 'm>) {
        let step = builder.plan.geometry.step;
        let address = match (self.own.write, self.own.read) {
            (Some(write), _) => Some(&self.writes[write].address),
            (None, Some(read)) => match (&self.logic[read], &builder.memory.reads[read]) {
                (Some(logic), _) => Some(&logic.address),
                (None, read) => {
                    let asynchronous = read.asynchronous.as_ref().map(|read| &read.address);
                    asynchronous.or(read.synchronous.as_ref().map(|read| &read.address))
                }
            },
            (None, None) => None,
        };
        let bits = (0..builder.plan.cell.address_bits as usize).map(|at| {
            let source = address.zip(at.checked_sub(step));
            source.map_or(NEVER, |(address, at)| address_bit(address, at))
        });
        let net = builder
            .nets
            .word(builder.rewriter, &bits.collect::<Vec<_>>());
        self.input("ADDR", net);
    }

    fn write(&mut self, builder: &mut Builder<'_, '_, 'm>, variant: &PortVariant, width: usize) {
        let geometry = &builder.plan.geometry;
        let library = builder.plan.cell;
        let byte = library.byte.map_or(width, |byte| width.min(byte as usize));
        let source = |bit: usize| geometry.source(self.column, bit);
        let (data, enables): (Word<'m>, Word<'m>) = match self.own.write {
            Some(write) => {
                let data = (0..width).map(|bit| {
                    source(bit).map_or(NEVER, |(_, lane)| self.writes[write].data[lane])
                });
                let enables = (0..width).step_by(byte).map(|bit| {
                    source(bit).map_or(NEVER, |(row, lane)| self.enables[write][row][lane])
                });
                (data.collect(), enables.collect())
            }
            None => (vec![NEVER; width], vec![NEVER; width / byte]),
        };
        let data = builder.nets.word(builder.rewriter, &data);
        self.input("WR_DATA", data);
        let enable = builder.nets.word(builder.rewriter, &enables);
        let has_widths = library.widths.mode != WidthMode::Fixed;
        let count = integer(enables.len() as u32);
        if variant.separate_byte_enables {
            let any = builder.nets.either(builder.rewriter, &enables);
            let any = builder.nets.bit(builder.rewriter, any);
            self.input("WR_EN", any);
            self.input("WR_BE", enable);
            if has_widths {
                self.parameter("WR_BE_WIDTH", count);
            }
        } else {
            self.input("WR_EN", enable);
            if has_widths && library.byte.is_some() {
                self.parameter("WR_EN_WIDTH", count);
            }
        }
    }

    /// Connects the enable and the resets of a synchronous read.
    fn control(&mut self, builder: &mut Builder<'_, '_, 'm>, variant: &PortVariant, width: usize) {
        let pins = self
            .own
            .read
            .and_then(|read| self.logic[read].as_ref())
            .map(|logic| &logic.pins);
        let reset = |kind: ResetKind| {
            let reset = pins.and_then(|pins| pins.reset.as_ref());
            reset.filter(|reset| reset.kind == kind)
        };
        let [sync_reset, async_reset] =
            [ResetKind::Synchronous, ResetKind::Asynchronous].map(reset);
        if variant.read_enable {
            let emulation = self
                .own
                .read
                .map(|read| &builder.plan.reads[read].synchronous);
            let clock_enables = emulation.is_some_and(|emulation| {
                (emulation.as_ref()).is_some_and(|emulation| emulation.enables_clock)
            });
            let enable = match (pins, clock_enables) {
                (Some(_), true) => ALWAYS,
                (Some(pins), false) => pins.enable,
                (None, _) => NEVER,
            };
            let enable = builder.nets.bit(builder.rewriter, enable);
            self.input("RD_EN", enable);
        }
        let own = variant
            .sync_reset
            .map_or(ResetValue::None, |reset| reset.value);
        let mut start: Option<Vec<bool>> = pins.map(|pins| {
            pins.start
                .iter()
                .map(|value| *value == Some(true))
                .collect()
        });
        for (name, value, reset) in [
            ("ARST", variant.async_reset, async_reset),
            ("SRST", own, sync_reset),
        ] {
            if value == ResetValue::None {
                continue;
            }
            let signal = reset.map_or(NEVER, |reset| reset.signal);
            let signal = builder.nets.bit(builder.rewriter, signal);
            self.input(&format!("RD_{name}"), signal);
            if value == ResetValue::Any {
                let values = reset.map(|reset| reset.values.clone());
                let values = self.lane_values(builder, values.as_deref(), width);
                self.parameter(&format!("RD_{name}_VALUE"), values);
            }
            if let (ResetValue::Initial, Some(reset)) = (value, reset) {
                start = Some(reset.values.clone());
            }
        }
        if variant.initial_read == ResetValue::Any {
            let values = self.lane_values(builder, start.as_deref(), width);
            self.parameter("RD_INIT_VALUE", values);
        }
    }

    fn lane_values(
        &self,
        builder: &Builder<'_, '_, 'm>,
        values: Option<&[bool]>,
        width: usize,
    ) -> Setting {
        let geometry = &builder.plan.geometry;
        bits(width, |bit| {
            let source = values.zip(geometry.source(self.column, bit));
            source.is_some_and(|(values, (_, lane))| values[lane])
        })
    }
}

pub(in crate::passes) fn record<'m>(
    outputs: &mut Outputs<'m>,
    targets: &Targets<'m>,
    data: &[Bit<'m>],
) {
    for (targets, bit) in targets.iter().zip(data) {
        outputs.extend(targets.iter().map(|target| (*target, *bit)));
    }
}
