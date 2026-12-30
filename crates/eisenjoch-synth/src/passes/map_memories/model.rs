use std::collections::HashMap;

use super::contents::InitialWords;
use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::pass::PassFailure;
use crate::passes::nets::Nets;
use crate::passes::pins::Literal;
use crate::rewrite::Rewriter;
use crate::view::{
    HwModule, Memory, MemoryRead, MemoryReadWrite, MemoryWrite, OpKind, Predicate, ReadUnderWrite,
    ResetKind, WriteUnderWrite,
};
use crate::wiring::Bit;

pub(in crate::passes) type Word<'m> = Vec<Bit<'m>>;

/// A memory with its ports. Each bit of a word is a lane, and every vector over the
/// lanes has their order.
pub(in crate::passes) struct MemoryModel<'m> {
    pub(in crate::passes) name: String,
    pub(in crate::passes) operation: Operation<'m>,
    pub(in crate::passes) ports: Vec<Operation<'m>>,
    pub(in crate::passes) depth: usize,
    pub(in crate::passes) width: usize,
    /// Whether the last of several writes to one address wins.
    pub(in crate::passes) is_ordered: bool,
    pub(in crate::passes) writes: Vec<Write<'m>>,
    pub(in crate::passes) reads: Vec<Read<'m>>,
    pub(in crate::passes) contents: Option<InitialWords>,
}

/// A clock, whose literal holds after the active edge.
#[derive(Clone, Copy, Debug)]
pub(in crate::passes) struct Clock<'m> {
    pub(in crate::passes) value: Value<'m>,
    pub(in crate::passes) literal: Literal<'m>,
}

impl PartialEq for Clock<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.literal == other.literal
    }
}

impl<'m> Clock<'m> {
    pub(in crate::passes) fn of(api: &'static Api, value: Value<'m>) -> Self {
        Self {
            value,
            literal: Literal::of(api, Bit::of(api, value, 0), true),
        }
    }
}

#[derive(Clone, Debug)]
pub(in crate::passes) struct Write<'m> {
    pub(in crate::passes) clock: Clock<'m>,
    pub(in crate::passes) address: Word<'m>,
    pub(in crate::passes) enable: Word<'m>,
    pub(in crate::passes) data: Word<'m>,
}

/// The bits of the design that show each lane.
pub(in crate::passes) type Targets<'m> = Vec<Vec<Bit<'m>>>;

/// A read port, which has at least one of the two forms.
#[derive(Clone, Debug)]
pub(in crate::passes) struct Read<'m> {
    pub(in crate::passes) asynchronous: Option<AsyncRead<'m>>,
    pub(in crate::passes) synchronous: Option<SyncRead<'m>>,
}

#[derive(Clone, Debug)]
pub(in crate::passes) struct AsyncRead<'m> {
    pub(in crate::passes) address: Word<'m>,
    pub(in crate::passes) targets: Targets<'m>,
}

/// Where the register of a read is, or would be, without a synchronous port.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::passes) enum ReadRegister {
    Address,
    Output,
}

/// A read whose data change at a clock edge only.
#[derive(Clone, Debug)]
pub(in crate::passes) struct SyncRead<'m> {
    pub(in crate::passes) register: ReadRegister,
    pub(in crate::passes) address: Word<'m>,
    pub(in crate::passes) targets: Targets<'m>,
    pub(in crate::passes) pins: ReadPins<'m>,
    /// What the port reads from an address that each write port writes.
    pub(in crate::passes) collisions: Vec<Collision>,
}

/// What controls the output register of a read. A reset outranks the enable.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::passes) struct ReadPins<'m> {
    pub(in crate::passes) clock: Clock<'m>,
    /// The output holds while this bit is low.
    pub(in crate::passes) enable: Bit<'m>,
    pub(in crate::passes) reset: Option<OutputReset<'m>>,
    pub(in crate::passes) start: Vec<Option<bool>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::passes) struct OutputReset<'m> {
    pub(in crate::passes) kind: ResetKind,
    pub(in crate::passes) signal: Bit<'m>,
    pub(in crate::passes) values: Vec<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::passes) enum Collision {
    /// Never happens, or may read anything.
    Undefined,
    Old,
    New,
}

impl Collision {
    /// What fulfils both, if there is such a thing.
    pub(in crate::passes) fn both(self, other: Self) -> Option<Self> {
        match (self, other) {
            (Self::Undefined, other) | (other, Self::Undefined) => Some(other),
            _ => (self == other).then_some(self),
        }
    }
}

pub(in crate::passes) const NEVER: Bit<'static> = Bit::Constant(false);
pub(in crate::passes) const ALWAYS: Bit<'static> = Bit::Constant(true);

/// The bits of a value that no wiring makes.
pub(in crate::passes) fn bits_of(value: Value<'_>, width: usize) -> Word<'_> {
    let indices = 0..width as u32;
    indices.map(|index| Bit::Signal { value, index }).collect()
}

/// A bit of an address, which has zeros above its width.
pub(in crate::passes) fn address_bit<'m>(address: &[Bit<'m>], at: usize) -> Bit<'m> {
    address.get(at).copied().unwrap_or(NEVER)
}

pub(in crate::passes) fn same_address<'m>(left: &[Bit<'m>], right: &[Bit<'m>]) -> bool {
    let mut bits = 0..left.len().max(right.len());
    bits.all(|at| address_bit(left, at) == address_bit(right, at))
}

impl<'m> MemoryModel<'m> {
    pub(super) fn bits(&self) -> usize {
        self.depth * self.width
    }

    /// Whether nothing reads the memory, or nothing gives it a value.
    pub(in crate::passes) fn has_no_use(&self) -> bool {
        self.reads.is_empty() || self.writes.is_empty() && self.contents.is_none()
    }

    /// The memories of a module, whose ports use the logic that joins enables and masks.
    pub(in crate::passes) fn all(
        module: HwModule<'m>,
        rewriter: &mut Rewriter<'m>,
        nets: &mut Nets<'m>,
    ) -> Result<Vec<Self>, PassFailure> {
        let mut memories = Vec::new();
        let mut ports: HashMap<Value<'m>, Vec<Operation<'m>>> = HashMap::new();
        for operation in module.operation().body() {
            match OpKind::read(operation) {
                Some(OpKind::Memory(memory)) => memories.push((operation, memory)),
                Some(
                    OpKind::MemoryRead(MemoryRead { memory, .. })
                    | OpKind::MemoryWrite(MemoryWrite { memory, .. })
                    | OpKind::MemoryReadWrite(MemoryReadWrite { memory, .. }),
                ) => ports.entry(memory).or_default().push(operation),
                _ => {}
            }
        }
        let models = memories.into_iter().map(|(operation, memory)| {
            let ports = ports.remove(&operation.results()[0]).unwrap_or_default();
            Self::of(operation, &memory, ports, rewriter, nets)
        });
        models.collect()
    }

    fn of(
        operation: Operation<'m>,
        memory: &Memory<'m>,
        ports: Vec<Operation<'m>>,
        rewriter: &mut Rewriter<'m>,
        nets: &mut Nets<'m>,
    ) -> Result<Self, PassFailure> {
        let name = memory.label().to_owned();
        if memory.write_latency != 1 || memory.read_latency > 1 {
            return Err(PassFailure::MemoryLatency { memory: name });
        }
        let mut model = Self {
            name,
            operation,
            ports,
            depth: memory.depth as usize,
            width: memory.width as usize,
            is_ordered: memory.write_under_write == WriteUnderWrite::PortOrder,
            writes: Vec::new(),
            reads: Vec::new(),
            contents: (memory.contents).map(|contents| InitialWords::of(memory, contents)),
        };
        let is_registered = memory.read_latency == 1;
        for port in model.ports.clone() {
            rewriter.insert_before(port, port);
            match OpKind::read(port) {
                Some(OpKind::MemoryRead(MemoryRead {
                    address,
                    clock,
                    enable,
                    ..
                })) => {
                    model.add_read(
                        rewriter,
                        nets,
                        port,
                        [address, clock],
                        &[enable],
                        is_registered,
                    );
                }
                Some(OpKind::MemoryWrite(MemoryWrite {
                    address,
                    clock,
                    enable,
                    data,
                    mask,
                    ..
                })) => model.add_write(rewriter, nets, [address, clock, data], &[enable], mask),
                Some(OpKind::MemoryReadWrite(MemoryReadWrite {
                    address,
                    clock,
                    enable,
                    data,
                    write,
                    mask,
                    ..
                })) => {
                    let reads = rewriter.not(write);
                    let enables = [enable, Some(reads)];
                    model.add_read(
                        rewriter,
                        nets,
                        port,
                        [address, clock],
                        &enables,
                        is_registered,
                    );
                    let enables = [enable, Some(write)];
                    model.add_write(rewriter, nets, [address, clock, data], &enables, mask);
                }
                _ => unreachable!("only ports use a verified memory"),
            }
        }
        let under_write = match memory.read_under_write {
            ReadUnderWrite::Undefined => Collision::Undefined,
            ReadUnderWrite::Old => Collision::Old,
            ReadUnderWrite::New => Collision::New,
        };
        for read in model
            .reads
            .iter_mut()
            .filter_map(|read| read.synchronous.as_mut())
        {
            let clocks = model.writes.iter().map(|write| write.clock);
            let collisions = clocks.map(|clock| match clock == read.pins.clock {
                true => under_write,
                false => Collision::Undefined,
            });
            read.collisions = collisions.collect();
        }
        Ok(model)
    }

    fn add_read(
        &mut self,
        rewriter: &Rewriter<'m>,
        nets: &mut Nets<'m>,
        port: Operation<'m>,
        [address, clock]: [Value<'m>; 2],
        enables: &[Option<Value<'m>>],
        is_registered: bool,
    ) {
        let api = rewriter.api();
        let address = Bit::all(api, address).collect();
        let lanes = bits_of(port.results()[0], self.width).into_iter();
        let targets = lanes.map(|bit| vec![bit]).collect();
        let enables = enables.iter().flatten();
        let enables: Word<'m> = enables.map(|enable| Bit::of(api, *enable, 0)).collect();
        self.reads.push(match is_registered {
            false => Read {
                asynchronous: Some(AsyncRead { address, targets }),
                synchronous: None,
            },
            true => Read {
                asynchronous: None,
                synchronous: Some(SyncRead {
                    register: ReadRegister::Output,
                    address,
                    targets,
                    pins: ReadPins {
                        clock: Clock::of(api, clock),
                        enable: nets.every(rewriter, &enables),
                        reset: None,
                        start: vec![None; self.width],
                    },
                    collisions: Vec::new(),
                }),
            },
        });
    }

    fn add_write(
        &mut self,
        rewriter: &Rewriter<'m>,
        nets: &mut Nets<'m>,
        [address, clock, data]: [Value<'m>; 3],
        enables: &[Option<Value<'m>>],
        mask: Option<Value<'m>>,
    ) {
        let api = rewriter.api();
        let lanes = 0..self.width as u32;
        let enables = enables.iter().flatten();
        let enables: Word<'m> = enables.map(|enable| Bit::of(api, *enable, 0)).collect();
        let mut needed = Word::new();
        let address: Word<'m> = Bit::all(api, address).collect();
        let is_partial = (enables.iter())
            .map(|enable| self.without_range_check(api, *enable, &address, &mut needed))
            .fold(false, |found, finds| found | finds);
        let writes = nets.every(rewriter, if is_partial { &needed } else { &enables });
        let enable = match mask {
            None => vec![writes; self.width],
            Some(mask) => {
                let granularity = self.width as u32 / mask.width(api);
                let enables = lanes.map(|lane| {
                    let lane = Bit::of(api, mask, lane / granularity);
                    nets.every(rewriter, &[writes, lane])
                });
                enables.collect()
            }
        };
        self.writes.push(Write {
            clock: Clock::of(api, clock),
            address,
            enable,
            data: Bit::all(api, data).collect(),
        });
    }

    /// Collects what an enable needs besides an address below the depth, and tells if it
    /// asks for that. No read tells what a write above the depth does.
    fn without_range_check(
        &self,
        api: &'static Api,
        enable: Bit<'m>,
        address: &[Bit<'m>],
        needed: &mut Word<'m>,
    ) -> bool {
        let Bit::Signal { value, index } = enable else {
            needed.push(enable);
            return false;
        };
        let operation = value.defining_operation(api);
        let operands = operation.map(|operation| (OpKind::read(operation), operation.operands()));
        match operands {
            Some((Some(OpKind::And), operands)) => (operands.iter())
                .map(|operand| {
                    let bit = Bit::of(api, *operand, index);
                    self.without_range_check(api, bit, address, needed)
                })
                .fold(false, |found, finds| found | finds),
            Some((Some(OpKind::ICmp(Predicate::Ult)), operands))
                if Bit::all(api, operands[0]).eq(address.iter().copied())
                    && Bit::all(api, operands[1])
                        .enumerate()
                        .all(|(at, bit)| bit == Bit::Constant(self.depth >> at & 1 == 1)) =>
            {
                true
            }
            _ => {
                needed.push(enable);
                false
            }
        }
    }

    /// The bits that tell the words apart.
    pub(super) fn address_bits(&self) -> usize {
        self.depth.next_power_of_two().trailing_zeros() as usize
    }

    /// Whether registers can hold the memory.
    pub(in crate::passes) fn has_one_write_clock(&self) -> bool {
        let clocks = self.writes.windows(2);
        clocks
            .into_iter()
            .all(|pair| pair[0].clock == pair[1].clock)
    }
}
