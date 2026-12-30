use std::collections::HashMap;

use num_bigint::BigUint;

use super::model::{address_bit, bits_of, MemoryModel, Targets, Word, Write, ALWAYS, NEVER};
use super::registers::{OutputLogic, Surroundings};
use super::search::{pin_level, Emulation, Plan, PortChoice};
use crate::cell::{Cell, Declarations, Setting};
use crate::description::memory::{PortPins, PortVariant, ReadDuringWrite};
use crate::operation::Value;
use crate::passes::nets::Nets;
use crate::rewrite::Rewriter;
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
        let low = self.plan.shape.address_bits as usize;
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
        let groups = &self.plan.cell.groups;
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
            let size = groups[plan.port.group].ports.len();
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
        let plan = self.plan;
        let shape = plan.shape.parameters.iter();
        let mut made = Column {
            cell: Cell {
                module: plan.cell.name.clone(),
                inputs: Vec::new(),
                outputs: Vec::new(),
                parameters: shape
                    .map(|(name, value)| (name.clone(), integer(*value)))
                    .collect(),
            },
            reads: Vec::new(),
        };
        if let (Some(words), Some(parameter)) = (&self.memory.contents, &plan.cell.contents) {
            let width = plan.shape.width as usize;
            let depth = 1 << plan.shape.address_bits;
            let contents = bits(width * depth, |at| {
                let place = plan.geometry.source(column, at % width);
                let bit = place.map(|(row, lane)| words.bit(row * depth + at / width, lane));
                bit.flatten() == Some(true)
            });
            made.cell.parameters.push((parameter.clone(), contents));
        }
        for (at, group) in plan.cell.groups.iter().enumerate() {
            for (index, pins) in group.ports.iter().enumerate() {
                let own = uses[at].get(index).copied().unwrap_or_default();
                let choice = match (own.write, own.read) {
                    (Some(write), _) => plan.writes[write].port,
                    (None, Some(read)) => plan.reads[read].port,
                    (None, None) => PortChoice::unused(plan.cell, at),
                };
                let (_, variant) = choice.of(plan.cell);
                let mut port = PortBuilder {
                    pins,
                    variant,
                    column,
                    writes,
                    enables,
                    logic,
                    own,
                    made: &mut made,
                };
                port.connect(self);
            }
        }
        made
    }
}

/// Puts a read or a write on one port of a cell.
struct PortBuilder<'b, 't, 'm> {
    pins: &'t PortPins,
    variant: &'t PortVariant,
    column: usize,
    writes: &'b [Write<'m>],
    enables: &'b [Vec<Word<'m>>],
    logic: &'b [Option<OutputLogic<'m>>],
    own: Use,
    made: &'b mut Column<'m>,
}

impl<'m> PortBuilder<'_, '_, 'm> {
    fn parameter(&mut self, name: &str, setting: Setting) {
        let parameters = &mut self.made.cell.parameters;
        parameters.push((name.to_owned(), setting));
    }

    fn input(&mut self, name: &str, net: Value<'m>) {
        self.made.cell.inputs.push((name.to_owned(), net));
    }

    fn input_bit(&mut self, builder: &mut Builder<'_, '_, 'm>, name: &str, bit: Bit<'m>) {
        let net = builder.nets.bit(builder.rewriter, bit);
        self.input(name, net);
    }

    fn connect(&mut self, builder: &mut Builder<'_, '_, 'm>) {
        let pins = self.pins;
        for (name, value) in pins.options.iter().zip(&self.variant.options) {
            self.parameter(name, integer(*value));
        }
        self.clock(builder);
        self.address(builder);
        self.write(builder);
        self.control(builder);
        if let Some(pins) = &pins.read {
            let outputs = &mut self.made.cell.outputs;
            if let Some(read) = self.own.read {
                self.made.reads.push((read, outputs.len()));
            }
            outputs.push((pins.data.clone(), builder.plan.shape.width));
        }
    }

    /// Connects the clock and the enable of the port. An unused clock pin is low, but a
    /// pin that several ports use has the clock of the others.
    fn clock(&mut self, builder: &mut Builder<'_, '_, 'm>) {
        let pins = self.pins;
        if let Some(name) = &pins.clock {
            let write = self.own.write.map(|write| self.writes[write].clock);
            let read = self.own.read.and_then(|read| self.logic[read].as_ref());
            let clock = write.or_else(|| read.map(|logic| logic.pins.clock));
            let level = self.variant.clock.and_then(|pin| match pin.shared {
                Some(shared) => builder.plan.shared_clocks[shared],
                None => clock.map(|clock| pin_level(&clock, pin.edge)),
            });
            let mut inputs = self.made.cell.inputs.iter();
            if !inputs.any(|(known, _)| known == name) {
                let net = match level {
                    Some(level) => builder.nets.literal(builder.rewriter, level),
                    None => builder.nets.bit(builder.rewriter, NEVER),
                };
                self.input(name, net);
            }
        }
        let Some(name) = &pins.enable else {
            return;
        };
        let emulation = self.own.read.and_then(|read| {
            let emulation = builder.plan.reads[read].synchronous.as_ref()?;
            Some((emulation, self.logic[read].as_ref()?))
        });
        let enable = match emulation {
            Some((emulation, logic)) if emulation.enables_clock => {
                let mut enables = vec![logic.pins.enable];
                let output = self.variant.read.and_then(|read| read.output());
                if output.is_some_and(|output| output.during_write == ReadDuringWrite::NoChange) {
                    let writes = self.own.write.map(|write| &self.writes[write].enable);
                    enables.extend(writes.into_iter().flatten());
                }
                builder.nets.either(builder.rewriter, &enables)
            }
            _ if self.own.write.is_some() || self.own.read.is_some() => ALWAYS,
            _ => NEVER,
        };
        self.input_bit(builder, name, enable);
    }

    fn address(&mut self, builder: &mut Builder<'_, '_, 'm>) {
        let address = match (self.own.write, self.own.read) {
            (Some(write), _) => Some(&self.writes[write].address),
            (None, Some(read)) => match (&self.logic[read], &builder.memory.reads[read]) {
                (Some(logic), _) => Some(&logic.address),
                (None, read) => {
                    let asynchronous = read.asynchronous.as_ref().map(|read| &read.address);
                    asynchronous.or_else(|| read.synchronous.as_ref().map(|read| &read.address))
                }
            },
            (None, None) => None,
        };
        let bits = 0..builder.plan.shape.address_bits as usize;
        let bits = bits.map(|at| address.map_or(NEVER, |address| address_bit(address, at)));
        let net = builder
            .nets
            .word(builder.rewriter, &bits.collect::<Vec<_>>());
        self.input(&self.pins.address, net);
    }

    fn write(&mut self, builder: &mut Builder<'_, '_, 'm>) {
        let Some(pins) = &self.pins.write else {
            return;
        };
        let geometry = &builder.plan.geometry;
        let [width, lane] =
            [builder.plan.shape.width, builder.plan.shape.lane].map(|bits| bits as usize);
        let source = |bit: usize| geometry.source(self.column, bit);
        let (data, enables): (Word<'m>, Word<'m>) = match self.own.write {
            Some(write) => {
                let data = (0..width).map(|bit| {
                    source(bit).map_or(NEVER, |(_, lane)| self.writes[write].data[lane])
                });
                let enables = (0..width).step_by(lane).map(|bit| {
                    source(bit).map_or(NEVER, |(row, lane)| self.enables[write][row][lane])
                });
                (data.collect(), enables.collect())
            }
            None => (vec![NEVER; width], vec![NEVER; width / lane]),
        };
        for (name, word) in [(&pins.data, data), (&pins.enables, enables)] {
            let net = builder.nets.word(builder.rewriter, &word);
            self.input(name, net);
        }
    }

    /// Connects the enable and the reset of the output register.
    fn control(&mut self, builder: &mut Builder<'_, '_, 'm>) {
        let Some(own) = &self.pins.read else {
            return;
        };
        let pins = self.own.read.and_then(|read| self.logic[read].as_ref());
        let pins = pins.map(|logic| &logic.pins);
        let reset = pins.and_then(|pins| pins.reset.as_ref());
        let reset = reset.filter(|reset| reset.kind == ResetKind::Synchronous);
        if let Some(name) = &own.enable {
            let emulation = self.own.read.and_then(|read| {
                let emulation = &builder.plan.reads[read].synchronous;
                emulation.as_ref()
            });
            let enable = match (pins, emulation) {
                (
                    Some(_),
                    Some(Emulation {
                        enables_clock: true,
                        ..
                    }),
                ) => ALWAYS,
                (Some(pins), _) => pins.enable,
                (None, _) => NEVER,
            };
            self.input_bit(builder, name, enable);
        }
        if let Some(name) = &own.reset {
            let signal = reset.map_or(NEVER, |reset| reset.signal);
            self.input_bit(builder, name, signal);
        }
        if let Some(name) = &own.reset_value {
            let values = self.lane_values(builder, reset.map(|reset| reset.values.as_slice()));
            self.parameter(name, values);
        }
        if let Some(name) = &own.start {
            let start = pins.map(|pins| {
                let start = pins.start.iter().map(|value| *value == Some(true));
                start.collect::<Vec<_>>()
            });
            let values = self.lane_values(builder, start.as_deref());
            self.parameter(name, values);
        }
    }

    fn lane_values(&self, builder: &Builder<'_, '_, 'm>, values: Option<&[bool]>) -> Setting {
        let geometry = &builder.plan.geometry;
        bits(builder.plan.shape.width as usize, |bit| {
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
