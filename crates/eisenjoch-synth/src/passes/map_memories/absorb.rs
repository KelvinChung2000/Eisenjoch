use std::collections::HashSet;

use super::logic::Logic;
use super::model::{
    address_bit, same_address, AsyncRead, Clock, Collision, MemoryModel, OutputReset, ReadPins,
    ReadRegister, SyncRead, Word, Write, ALWAYS,
};
use crate::operation::{Operation, Value};
use crate::passes::nets::Nets;
use crate::passes::pins::{Clause, Condition, Data, Literal, Muxes, Pins};
use crate::polarity::Polarity;
use crate::rewrite::Rewriter;
use crate::view::{Constant, OpKind, Predicate, Register, ResetKind};
use crate::wiring::Bit;

/// Finds the registers that turn the asynchronous reads of a module into synchronous
/// ones, which is the `memory_dff` step of Yosys.
pub(super) struct Absorber<'a, 'm> {
    pub(super) muxes: &'a Muxes<'m>,
    pub(super) nets: &'a mut Nets<'m>,
    pub(super) logic: &'a mut Logic<'m>,
}

/// One bit of an output register.
struct OutputBit<'m> {
    held: Bit<'m>,
    clock: Clock<'m>,
    is_asynchronous: bool,
    pins: Pins<'m>,
    start: Option<bool>,
    /// What the bit loads instead of the lane, with the literal that selects it. The
    /// first one wins.
    bypasses: Vec<(Literal<'m>, Data<'m>)>,
}

impl<'m> Absorber<'_, 'm> {
    pub(super) fn absorb(&mut self, rewriter: &mut Rewriter<'m>, memory: &mut MemoryModel<'m>) {
        for at in 0..memory.reads.len() {
            let read = &memory.reads[at];
            let Some(asynchronous) = &read.asynchronous else {
                continue;
            };
            if read.synchronous.is_some() {
                continue;
            }
            let address = asynchronous.address.clone();
            let lanes: Vec<_> = (asynchronous.targets.iter())
                .map(|targets| targets.iter().copied().find(|bit| self.muxes.is_read(*bit)))
                .collect();
            rewriter.insert_before(memory.operation, memory.operation);
            let synchronous = self
                .output_register(rewriter, memory, &address, &lanes)
                .or_else(|| Self::address_register(rewriter, memory, at));
            memory.reads[at].synchronous = synchronous;
        }
    }

    /// The read with the register behind it, if nothing else uses the lanes.
    fn output_register(
        &mut self,
        rewriter: &Rewriter<'m>,
        memory: &MemoryModel<'m>,
        address: &Word<'m>,
        lanes: &[Option<Bit<'m>>],
    ) -> Option<SyncRead<'m>> {
        let bits = lanes.iter().map(|lane| match lane {
            Some(lane) => self.output_bit(rewriter, *lane).map(Some),
            None => Some(None),
        });
        let bits = bits.collect::<Option<Vec<_>>>()?;
        let first = bits.iter().flatten().next()?;
        let is_alike = |bit: &OutputBit<'m>| {
            bit.clock == first.clock
                && bit.is_asynchronous == first.is_asynchronous
                && same_clauses(&bit.pins.enable, &first.pins.enable)
                && match (&bit.pins.reset, &first.pins.reset) {
                    (Some((_, left)), Some((_, right))) => same_condition(left, right),
                    (left, right) => left.is_none() && right.is_none(),
                }
        };
        if !bits.iter().flatten().all(is_alike) {
            return None;
        }
        let active = Self::when_loading(first);
        let mut collisions = Vec::new();
        for write in &memory.writes {
            collisions.push(match write.clock == first.clock {
                true => self.collision(write, address, &bits, &active)?,
                false => Collision::Undefined,
            });
        }
        if !self.bypasses_are_known(memory, address, &bits, &active) {
            return None;
        }
        let enable = vec![first.pins.enable.clone()];
        let values = |bits: &[Option<OutputBit<'m>>]| {
            let resets = bits.iter().map(|bit| bit.as_ref()?.pins.reset.as_ref());
            resets
                .map(|reset| reset.is_some_and(|(value, _)| *value))
                .collect()
        };
        let reset = first.pins.reset.as_ref().map(|(_, condition)| OutputReset {
            kind: match first.is_asynchronous {
                true => ResetKind::Asynchronous,
                false => ResetKind::Synchronous,
            },
            signal: self.condition(rewriter, condition),
            values: values(&bits),
        });
        Some(SyncRead {
            register: ReadRegister::Output,
            address: address.clone(),
            targets: (bits.iter())
                .map(|bit| bit.iter().map(|bit| bit.held).collect())
                .collect(),
            pins: ReadPins {
                clock: first.clock,
                enable: self.condition(rewriter, &enable),
                reset,
                start: (bits.iter())
                    .map(|bit| bit.as_ref().and_then(|bit| bit.start))
                    .collect(),
            },
            collisions,
        })
    }

    fn condition(&mut self, rewriter: &Rewriter<'m>, condition: &Condition<'m>) -> Bit<'m> {
        if condition.iter().any(Vec::is_empty) {
            ALWAYS
        } else {
            let net = self.nets.condition(rewriter, condition, Polarity::Positive);
            Bit::of(rewriter.api(), net, 0)
        }
    }

    /// Follows the only reader of a lane through muxes up to a register.
    fn output_bit(&self, rewriter: &Rewriter<'m>, lane: Bit<'m>) -> Option<OutputBit<'m>> {
        let mut path = HashSet::from([lane]);
        let mut bit = lane;
        let (operation, index) = loop {
            let reader = self.muxes.sole_reader(bit)?;
            let result = reader.operation.results().first().copied()?;
            let next = Bit::Signal {
                value: result,
                index: reader.index,
            };
            match OpKind::read(reader.operation)? {
                OpKind::Mux if reader.operand > 0 => {
                    path.insert(next);
                    bit = next;
                }
                OpKind::Register(_) if reader.operand == 0 => {
                    break (reader.operation, reader.index);
                }
                _ => return None,
            }
        };
        let (register, _) = fir_register(operation)?;
        let api = rewriter.api();
        let held = Bit::Signal {
            value: operation.results()[0],
            index,
        };
        let mut reset = None;
        let mut is_asynchronous = false;
        if let Some(source) = register.reset {
            let value = Bit::of(api, source.value, index).constant()?;
            let signal = self.logic.literal(Bit::of(api, source.signal, 0), true);
            is_asynchronous = source.kind == ResetKind::Asynchronous;
            reset = Some((value, vec![vec![signal.into()]]));
        }
        let mut pins = Pins {
            reset,
            enable: Vec::new(),
            data: Data::Bit(Bit::of(api, register.next, index)),
        };
        self.muxes.absorb(&mut pins, held, !is_asynchronous);
        let bypasses = self.bypasses(&pins.data, lane, &path)?;
        let preset = register.preset.as_ref().map(|preset| preset.value());
        Some(OutputBit {
            held,
            clock: Clock::of(api, register.clock),
            is_asynchronous,
            pins,
            start: preset.map(|preset| preset.bit(index.into())),
            bypasses,
        })
    }

    /// The muxes between the data of a register and a lane.
    fn bypasses(
        &self,
        data: &Data<'m>,
        lane: Bit<'m>,
        path: &HashSet<Bit<'m>>,
    ) -> Option<Vec<(Literal<'m>, Data<'m>)>> {
        if *data == Data::Bit(lane) {
            return Some(Vec::new());
        }
        if matches!(data, Data::Bit(bit) if !path.contains(bit)) {
            return None;
        }
        let (select, [high, low]) = self.muxes.arms(data)?;
        let (when, other, mut inner) = match self.bypasses(&low, lane, path) {
            Some(inner) => (select, high, inner),
            None => (select.negated(), low, self.bypasses(&high, lane, path)?),
        };
        inner.insert(0, (when, other));
        Some(inner)
    }

    /// Literals that all hold when the register loads its data.
    fn when_loading(bit: &OutputBit<'m>) -> Vec<Literal<'m>> {
        let single = |clause: &Clause<'m>| match clause.0.as_slice() {
            [literal] => Some(*literal),
            _ => None,
        };
        let enables = bit.pins.enable.iter().filter_map(single);
        let products = bit.pins.reset.iter().flat_map(|(_, condition)| condition);
        let resets = products.filter_map(|product| match product.as_slice() {
            [clause] => single(clause).map(Literal::negated),
            _ => None,
        });
        enables.chain(resets).collect()
    }

    /// What the register loads when `write` writes to the address of the read, or
    /// `None` if the lanes differ.
    fn collision(
        &mut self,
        write: &Write<'m>,
        address: &Word<'m>,
        bits: &[Option<OutputBit<'m>>],
        active: &[Literal<'m>],
    ) -> Option<Collision> {
        let mut collision = Collision::Undefined;
        for (lane, bit) in bits.iter().enumerate() {
            let Some(bit) = bit else {
                continue;
            };
            let enable = self.logic.literal(write.enable[lane], true);
            if self.never_meets(write, address, enable, active) {
                continue;
            }
            let bypassed = (bit.bypasses.iter())
                .any(|(when, data)| self.is_bypass(write, lane, address, active, *when, data));
            let found = match bypassed {
                true => Collision::New,
                false => Collision::Old,
            };
            collision = collision.both(found)?;
        }
        Some(collision)
    }

    fn never_meets(
        &mut self,
        write: &Write<'m>,
        address: &Word<'m>,
        enable: Literal<'m>,
        active: &[Literal<'m>],
    ) -> bool {
        differs(&write.address, address) || self.logic.exclude(&[active, &[enable]].concat())
    }

    /// Whether `when` holds, while the register loads, exactly if the write hits the
    /// address of the read, and whether `data` is what the write writes.
    fn is_bypass(
        &mut self,
        write: &Write<'m>,
        lane: usize,
        address: &Word<'m>,
        active: &[Literal<'m>],
        when: Literal<'m>,
        data: &Data<'m>,
    ) -> bool {
        if *data != Data::Bit(write.data[lane]) {
            return false;
        }
        let enable = self.logic.literal(write.enable[lane], true);
        let mut hits = vec![enable];
        if !same_address(&write.address, address) {
            let Some(equal) = self.comparison(when, &write.address, address) else {
                return false;
            };
            hits.push(equal);
        }
        let implied = |logic: &mut Logic<'m>, hit: &Literal<'m>| {
            logic.exclude(&[active, &[when, hit.negated()]].concat())
        };
        hits.iter().all(|hit| implied(self.logic, hit))
            && self
                .logic
                .exclude(&[active, &hits, &[when.negated()]].concat())
    }

    /// The comparison of the two addresses in the logic that makes `when`.
    fn comparison(
        &self,
        when: Literal<'m>,
        left: &Word<'m>,
        right: &Word<'m>,
    ) -> Option<Literal<'m>> {
        let mut pending = vec![when];
        while let Some(literal) = pending.pop() {
            let Bit::Signal { value, index } = literal.bit else {
                continue;
            };
            let api = self.logic.api();
            let Some(operation) = value.defining_operation(api) else {
                continue;
            };
            let operands = operation.operands();
            match (OpKind::read(operation), literal.active) {
                (Some(OpKind::ICmp(Predicate::Eq)), true)
                | (Some(OpKind::ICmp(Predicate::Ne)), false) => {
                    let [first, second] = [operands[0], operands[1]]
                        .map(|side| Bit::all(api, side).collect::<Vec<_>>());
                    if (same_address(&first, left) && same_address(&second, right))
                        || (same_address(&first, right) && same_address(&second, left))
                    {
                        return Some(literal);
                    }
                }
                (Some(OpKind::And), true) | (Some(OpKind::Or), false) => {
                    let bits = operands.iter().map(|side| Bit::of(api, *side, index));
                    pending.extend(bits.map(|bit| self.logic.literal(bit, literal.active)));
                }
                (Some(OpKind::Mux), _) => {
                    let [high, low] = [1, 2].map(|arm| Bit::of(api, operands[arm], index));
                    let select = Bit::of(api, operands[0], 0);
                    let off = Bit::Constant(!literal.active);
                    if low == off {
                        pending.push(self.logic.literal(select, true));
                        pending.push(self.logic.literal(high, literal.active));
                    } else if high == off {
                        pending.push(self.logic.literal(select, false));
                        pending.push(self.logic.literal(low, literal.active));
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// Whether every mux in front of the register is the bypass of a write port. Two of
    /// them have to be in the order of the ports.
    fn bypasses_are_known(
        &mut self,
        memory: &MemoryModel<'m>,
        address: &Word<'m>,
        bits: &[Option<OutputBit<'m>>],
        active: &[Literal<'m>],
    ) -> bool {
        bits.iter().enumerate().all(|(lane, bit)| {
            let mut later: Option<usize> = None;
            bit.iter()
                .flat_map(|bit| &bit.bypasses)
                .all(|(when, data)| {
                    if self.logic.exclude(&[active, &[*when]].concat()) {
                        return true;
                    }
                    let port = (0..memory.writes.len()).find(|port| {
                        let write = &memory.writes[*port];
                        self.is_bypass(write, lane, address, active, *when, data)
                    });
                    let is_in_order = match (port, later) {
                        (Some(port), Some(later)) => {
                            port < later
                                || !memory.is_ordered
                                || self.are_exclusive(&memory.writes[port], &memory.writes[later])
                        }
                        (port, _) => port.is_some(),
                    };
                    later = port;
                    is_in_order
                })
        })
    }

    fn are_exclusive(&mut self, left: &Write<'m>, right: &Write<'m>) -> bool {
        self.logic.writes_exclude(left, right)
    }

    /// The read with the registers of its address, which every write then has to pass.
    /// Before the first edge, it shows what the memory starts with at the start of the address.
    fn address_register(
        rewriter: &Rewriter<'m>,
        memory: &MemoryModel<'m>,
        read: usize,
    ) -> Option<SyncRead<'m>> {
        let api = rewriter.api();
        let AsyncRead { address, targets } = memory.reads[read].asynchronous.as_ref()?;
        let mut clock: Option<Clock<'m>> = None;
        let mut loaded: Vec<(Value<'m>, Value<'m>)> = Vec::new();
        let mut next = Vec::new();
        let mut start = Vec::new();
        for bit in address {
            let Bit::Signal { value, index } = *bit else {
                next.push(*bit);
                start.push(bit.constant());
                continue;
            };
            let (register, known) = fir_register(value.defining_operation(api)?)?;
            let preset = register.preset.as_ref().map(Constant::value);
            start.push(preset.map(|preset| preset.bit(index.into())));
            let own = Clock::of(api, register.clock);
            if clock.get_or_insert(own) != &own {
                return None;
            }
            let seen = loaded.iter().find(|(register, _)| *register == known);
            let word = match (seen, register.reset) {
                (Some((_, word)), _) => *word,
                (None, None) => register.next,
                (None, Some(reset)) if reset.kind == ResetKind::Synchronous => {
                    rewriter.mux(reset.signal, reset.value, register.next)
                }
                _ => return None,
            };
            loaded.push((known, word));
            next.push(Bit::of(api, word, index));
        }
        let clock = clock?;
        if memory.writes.iter().any(|write| write.clock != clock) {
            return None;
        }
        let start = match &memory.contents {
            Some(contents) => contents.at(start.into_iter()),
            None => vec![None; memory.width],
        };
        Some(SyncRead {
            register: ReadRegister::Address,
            address: next,
            targets: targets.clone(),
            pins: ReadPins {
                clock,
                enable: ALWAYS,
                reset: None,
                start,
            },
            collisions: vec![Collision::New; memory.writes.len()],
        })
    }
}

fn fir_register(operation: Operation<'_>) -> Option<(Register<'_>, Value<'_>)> {
    if operation.name() != "seq.firreg" {
        return None;
    }
    match OpKind::read(operation)? {
        OpKind::Register(register) => Some((register, operation.results()[0])),
        _ => None,
    }
}

/// Whether the addresses have different constant bits.
fn differs<'m>(left: &[Bit<'m>], right: &[Bit<'m>]) -> bool {
    (0..left.len().max(right.len())).any(|at| {
        let [left, right] = [left, right].map(|address| address_bit(address, at).constant());
        left.zip(right).is_some_and(|(left, right)| left != right)
    })
}

fn same_clauses<'m>(left: &[Clause<'m>], right: &[Clause<'m>]) -> bool {
    let set = |clauses: &[Clause<'m>]| clauses.iter().cloned().collect::<HashSet<_>>();
    left == right || set(left) == set(right)
}

fn same_condition<'m>(left: &Condition<'m>, right: &Condition<'m>) -> bool {
    left.len() == right.len()
        && (left.iter().zip(right)).all(|(left, right)| same_clauses(left, right))
}
