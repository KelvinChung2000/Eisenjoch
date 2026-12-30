use std::collections::HashMap;

use super::error::MemoryComplaint;
use crate::ffi::Api;
use crate::operation::Value;
use crate::view::{
    ClockLevel, Constant, Direction, HwModule, MemoryWrite, OpKind, Predicate, Register, ResetKind,
};

/// A bit of the description. Its operands have smaller indices.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Bit(u32);

impl Bit {
    pub(super) const LOW: Self = Self(0);
    pub(super) const HIGH: Self = Self(1);

    fn constant(value: bool) -> Self {
        match value {
            false => Self::LOW,
            true => Self::HIGH,
        }
    }

    fn index(self) -> usize {
        self.0 as usize
    }
}

pub(super) type Word = Vec<Bit>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) struct InputId(pub(super) usize);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    Constant,
    Input {
        input: InputId,
        bit: u32,
    },
    /// Whether two inputs have the same value.
    Equal {
        left: InputId,
        right: InputId,
    },
    /// A bit of the word that the memory holds at the address of an input.
    Stored {
        address: InputId,
        bit: u32,
    },
    Held {
        register: usize,
        bit: u32,
    },
    And(Bit, Bit),
    Or(Bit, Bit),
    Xor(Bit, Bit),
    Mux {
        select: Bit,
        high: Bit,
        low: Bit,
    },
}

#[derive(Clone, Debug)]
pub(super) struct Input {
    pub(super) name: String,
    pub(super) width: u32,
    first: Bit,
}

impl Input {
    pub(super) fn bit(&self, bit: u32) -> Bit {
        Bit(self.first.0 + bit)
    }

    pub(super) fn bits(&self) -> impl Iterator<Item = Bit> + '_ {
        (0..self.width).map(|bit| self.bit(bit))
    }
}

#[derive(Clone, Debug)]
pub(super) struct HeldWord {
    pub(super) held: Word,
    pub(super) next: Word,
    pub(super) clock: Clock,
    pub(super) start: Option<Constant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Clock {
    pub(super) pin: InputId,
    pub(super) rises: bool,
}

#[derive(Clone, Debug)]
pub(super) struct WriteOp {
    pub(super) address: InputId,
    pub(super) clock: Clock,
    pub(super) data: Word,
    pub(super) enables: Word,
}

/// The logic of a description around its memory, bit by bit.
#[derive(Debug)]
pub(super) struct Gates {
    gates: Vec<Gate>,
    pub(super) inputs: Vec<Input>,
    pub(super) outputs: Vec<(String, Word)>,
    pub(super) registers: Vec<HeldWord>,
    pub(super) writes: Vec<WriteOp>,
    pub(super) address_bits: u32,
    pub(super) width: u32,
    /// What the memory starts with, from the lowest bit of the first word on.
    pub(super) contents: Option<Vec<Option<bool>>>,
}

/// The value of each bit in a situation. It is a constant, equal to a bit that has no
/// gate, or unknown.
pub(super) struct Values(Vec<Bit>);

const UNKNOWN: Bit = Bit(u32::MAX);

impl Values {
    /// The constant or the bit without a gate that `bit` equals.
    pub(super) fn of(&self, bit: Bit) -> Option<Bit> {
        let value = self.0[bit.index()];
        (value != UNKNOWN).then_some(value)
    }

    pub(super) fn are(&self, word: &[Bit], expected: Bit) -> bool {
        word.iter().all(|bit| self.of(*bit) == Some(expected))
    }

    pub(super) fn show(&self, word: &[Bit], expected: &[Bit]) -> bool {
        let word = word.iter().map(|bit| self.of(*bit));
        word.eq(expected.iter().copied().map(Some))
    }
}

/// The inputs that a word depends on in a situation.
#[derive(Debug, Default)]
pub(super) struct Dependencies {
    /// Those of which the word can show a bit.
    pub(super) data: Vec<InputId>,
    /// Those that drive a gate or a select.
    pub(super) control: Vec<InputId>,
    pub(super) registers: Vec<usize>,
    /// The addresses of the stored words.
    pub(super) addresses: Vec<InputId>,
}

impl Gates {
    fn gate(&self, bit: Bit) -> Gate {
        self.gates[bit.index()]
    }

    /// Whether `value` is a bit of the word that the memory holds at `address`.
    pub(super) fn stores(&self, value: Bit, address: InputId, bit: u32) -> bool {
        self.gate(value) == Gate::Stored { address, bit }
    }

    pub(super) fn input(&self, input: InputId) -> &Input {
        &self.inputs[input.0]
    }

    /// Computes all bits, with `set` in the place of bits without a gate.
    pub(super) fn evaluate(&self, set: impl IntoIterator<Item = (Bit, Bit)>) -> Values {
        let mut values: Vec<_> = (0..self.gates.len() as u32).map(Bit).collect();
        for (bit, value) in set {
            values[bit.index()] = value;
        }
        for (at, gate) in self.gates.iter().enumerate() {
            let of = |bit: Bit| values[bit.index()];
            let value = match *gate {
                Gate::And(left, right) => match (of(left), of(right)) {
                    (Bit::LOW, _) | (_, Bit::LOW) => Bit::LOW,
                    (Bit::HIGH, other) | (other, Bit::HIGH) => other,
                    (left, right) if left == right => left,
                    _ => UNKNOWN,
                },
                Gate::Or(left, right) => match (of(left), of(right)) {
                    (Bit::HIGH, _) | (_, Bit::HIGH) => Bit::HIGH,
                    (Bit::LOW, other) | (other, Bit::LOW) => other,
                    (left, right) if left == right => left,
                    _ => UNKNOWN,
                },
                Gate::Xor(left, right) => match (of(left), of(right)) {
                    (Bit::LOW, other) | (other, Bit::LOW) => other,
                    (Bit::HIGH, Bit::HIGH) => Bit::LOW,
                    (left, right) if left == right && left != UNKNOWN => Bit::LOW,
                    _ => UNKNOWN,
                },
                Gate::Mux { select, high, low } => match (of(select), of(high), of(low)) {
                    (Bit::HIGH, high, _) => high,
                    (Bit::LOW, _, low) => low,
                    (_, high, low) if high == low => high,
                    _ => UNKNOWN,
                },
                Gate::Constant
                | Gate::Input { .. }
                | Gate::Equal { .. }
                | Gate::Stored { .. }
                | Gate::Held { .. } => continue,
            };
            values[at] = value;
        }
        Values(values)
    }

    /// Finds what the bits of `shown` and of `gates` still depend on in a situation. An
    /// input among the gates is a control.
    pub(super) fn dependencies(
        &self,
        shown: &[Bit],
        gates: &[Bit],
        values: &Values,
    ) -> Dependencies {
        let mut found = Dependencies::default();
        let mut seen = vec![[false; 2]; self.gates.len()];
        let shown = shown.iter().map(|bit| (*bit, false));
        let gates = gates.iter().map(|bit| (*bit, true));
        let mut open: Vec<_> = shown.chain(gates).collect();
        while let Some((bit, is_control)) = open.pop() {
            let bit = values.of(bit).unwrap_or(bit);
            if std::mem::replace(&mut seen[bit.index()][usize::from(is_control)], true) {
                continue;
            }
            match self.gate(bit) {
                Gate::Constant | Gate::Equal { .. } => {}
                Gate::Stored { address, .. } => add(&mut found.addresses, address),
                Gate::Input { input, .. } if is_control => add(&mut found.control, input),
                Gate::Input { input, .. } => add(&mut found.data, input),
                Gate::Held { register, .. } => add(&mut found.registers, register),
                Gate::And(left, right) | Gate::Or(left, right) | Gate::Xor(left, right) => {
                    open.extend([(left, true), (right, true)]);
                }
                Gate::Mux { select, high, low } => match values.of(select) {
                    Some(Bit::HIGH) => open.push((high, is_control)),
                    Some(Bit::LOW) => open.push((low, is_control)),
                    _ => open.extend([(select, true), (high, is_control), (low, is_control)]),
                },
            }
        }
        found
    }

    /// The comparisons of the addresses of two ports.
    pub(super) fn comparisons(&self) -> impl Iterator<Item = (Bit, [InputId; 2])> + '_ {
        let gates = (0..).map(Bit).zip(&self.gates);
        gates.filter_map(|(bit, gate)| match gate {
            Gate::Equal { left, right } => Some((bit, [*left, *right])),
            _ => None,
        })
    }

    /// The input of which `word` is the value.
    pub(super) fn whole_input(&self, word: &[Bit]) -> Option<InputId> {
        let Gate::Input { input, bit: 0 } = self.gate(*word.first()?) else {
            return None;
        };
        self.input(input)
            .bits()
            .eq(word.iter().copied())
            .then_some(input)
    }
}

fn add<T: PartialEq>(known: &mut Vec<T>, new: T) {
    if !known.contains(&new) {
        known.push(new);
    }
}

/// Reads a module into gates.
pub(super) struct GateReader<'m> {
    api: &'static Api,
    gates: Gates,
    /// The words that are read. One without bits is being read.
    known: HashMap<Value<'m>, Option<Word>>,
}

impl<'m> GateReader<'m> {
    pub(super) fn read(module: HwModule<'m>) -> Result<Gates, MemoryComplaint> {
        let mut reader = Self {
            api: module.operation().api,
            gates: Gates {
                gates: vec![Gate::Constant; 2],
                inputs: Vec::new(),
                outputs: Vec::new(),
                registers: Vec::new(),
                writes: Vec::new(),
                address_bits: 0,
                width: 0,
                contents: None,
            },
            known: HashMap::new(),
        };
        let ports = module.ports();
        for port in ports
            .iter()
            .filter(|port| port.direction == Direction::Input)
        {
            let width = port.ty.width() as u32;
            let input = InputId(reader.gates.inputs.len());
            let bits: Word = (0..width)
                .map(|bit| reader.add(Gate::Input { input, bit }))
                .collect();
            reader.gates.inputs.push(Input {
                name: port.name.to_owned(),
                width,
                first: bits[0],
            });
            reader.known.insert(port.value, Some(bits));
        }
        reader.memory(module)?;
        for port in ports
            .iter()
            .filter(|port| port.direction == Direction::Output)
        {
            let word = reader.word(port.value)?;
            reader.gates.outputs.push((port.name.to_owned(), word));
        }
        Ok(reader.gates)
    }

    fn add(&mut self, gate: Gate) -> Bit {
        self.gates.gates.push(gate);
        Bit(self.gates.gates.len() as u32 - 1)
    }

    fn not(&mut self, bit: Bit) -> Bit {
        match bit {
            Bit::LOW => Bit::HIGH,
            Bit::HIGH => Bit::LOW,
            bit => self.add(Gate::Xor(bit, Bit::HIGH)),
        }
    }

    fn all(&mut self, bits: impl IntoIterator<Item = Bit>) -> Bit {
        let bits = bits.into_iter().filter(|bit| *bit != Bit::HIGH);
        let all = bits.reduce(|left, right| self.add(Gate::And(left, right)));
        all.unwrap_or(Bit::HIGH)
    }

    /// Finds the memory, its registers and its writes. The registers come first, since
    /// their outputs drive the logic in front of them.
    fn memory(&mut self, module: HwModule<'m>) -> Result<(), MemoryComplaint> {
        let mut memories = Vec::new();
        let mut registers = Vec::new();
        let mut writes = Vec::new();
        for operation in module.operation().body() {
            match OpKind::read(operation) {
                Some(OpKind::Memory(memory)) => memories.push(memory),
                Some(OpKind::Register(register)) => {
                    let result = operation.results()[0];
                    let index = registers.len();
                    let held: Word = (0..result.width(self.api))
                        .map(|bit| {
                            self.add(Gate::Held {
                                register: index,
                                bit,
                            })
                        })
                        .collect();
                    self.known.insert(result, Some(held.clone()));
                    registers.push((register, held));
                }
                Some(OpKind::MemoryWrite(write)) => writes.push(write),
                _ => {}
            }
        }
        let [memory] = memories.as_slice() else {
            return Err(MemoryComplaint::Memories {
                count: memories.len(),
            });
        };
        if !memory.depth.is_power_of_two() || memory.depth == 1 {
            return Err(MemoryComplaint::Depth {
                depth: memory.depth,
            });
        }
        self.gates.address_bits = memory.depth.trailing_zeros();
        self.gates.width = memory.width;
        self.gates.contents = memory.contents.map(|contents| {
            let words = 0..memory.depth;
            let bits = words.flat_map(|word| (0..memory.width).map(move |lane| (word, lane)));
            bits.map(|(word, lane)| contents.bit(word, lane)).collect()
        });
        for (register, held) in registers {
            let register = self.register(&register, held)?;
            self.gates.registers.push(register);
        }
        for write in writes {
            let write = self.write(&write)?;
            self.gates.writes.push(write);
        }
        Ok(())
    }

    fn register(
        &mut self,
        register: &Register<'m>,
        held: Word,
    ) -> Result<HeldWord, MemoryComplaint> {
        let mut next = self.word(register.next)?;
        if let Some(enable) = register.enable {
            let select = self.word(enable)?[0];
            next = self.mux(select, &next, &held);
        }
        if let Some(reset) = register.reset {
            if reset.kind == ResetKind::Asynchronous {
                return Err(MemoryComplaint::AsynchronousReset {
                    register: register.name.unwrap_or_default().to_owned(),
                });
            }
            let select = self.word(reset.signal)?[0];
            let value = self.word(reset.value)?;
            next = self.mux(select, &value, &next);
        }
        Ok(HeldWord {
            clock: self.clock(register.clock)?,
            start: register.preset.clone(),
            held,
            next,
        })
    }

    fn write(&mut self, write: &MemoryWrite<'m>) -> Result<WriteOp, MemoryComplaint> {
        let data = self.word(write.data)?;
        let enable = match write.enable {
            Some(enable) => self.word(enable)?[0],
            None => Bit::HIGH,
        };
        let mask = match write.mask {
            Some(mask) => self.word(mask)?,
            None => vec![Bit::HIGH],
        };
        let mask: Word = mask
            .into_iter()
            .map(|mask| self.all([enable, mask]))
            .collect();
        let lane = data.len() / mask.len();
        Ok(WriteOp {
            address: self.address(write.address)?,
            clock: self.clock(write.clock)?,
            enables: (0..data.len()).map(|bit| mask[bit / lane]).collect(),
            data,
        })
    }

    fn address(&mut self, address: Value<'m>) -> Result<InputId, MemoryComplaint> {
        let word = self.word(address)?;
        let input = self.gates.whole_input(&word);
        input.ok_or(MemoryComplaint::Role { role: "address" })
    }

    fn clock(&mut self, clock: Value<'m>) -> Result<Clock, MemoryComplaint> {
        let mut bit = self.word(clock)?[0];
        let mut rises = true;
        while let Gate::Xor(inverted, Bit::HIGH) = self.gates.gate(bit) {
            rises = !rises;
            bit = inverted;
        }
        let pin = self.gates.whole_input(&[bit]);
        let pin = pin.ok_or(MemoryComplaint::Role { role: "clock" })?;
        Ok(Clock { pin, rises })
    }

    fn mux(&mut self, select: Bit, high: &[Bit], low: &[Bit]) -> Word {
        let arms = high.iter().zip(low);
        let word = arms.map(|(high, low)| {
            self.add(Gate::Mux {
                select,
                high: *high,
                low: *low,
            })
        });
        word.collect()
    }

    /// The bits of a value, the least significant one first.
    fn word(&mut self, value: Value<'m>) -> Result<Word, MemoryComplaint> {
        match self.known.insert(value, None) {
            Some(Some(word)) => {
                self.known.insert(value, Some(word.clone()));
                return Ok(word);
            }
            Some(None) => return Err(MemoryComplaint::Loop),
            None => {}
        }
        let operation = value
            .defining_operation(self.api)
            .expect("the inputs are known");
        let kind = OpKind::read(operation);
        let mut operands = Vec::new();
        if !matches!(kind, Some(OpKind::MemoryRead(_))) {
            for operand in operation.operands() {
                operands.push(self.word(operand)?);
            }
        }
        let bitwise = |reader: &mut Self, gate: fn(Bit, Bit) -> Gate| {
            let mut operands = operands.iter().cloned();
            let first = operands.next().expect("a verified gate has an operand");
            operands.fold(first, |left, right| {
                let bits = left.into_iter().zip(right);
                bits.map(|(left, right)| reader.add(gate(left, right)))
                    .collect()
            })
        };
        let word = match kind {
            Some(OpKind::Constant(constant)) => {
                let value = constant.value();
                let bits = 0..u64::from(constant.width);
                bits.map(|bit| Bit::constant(value.bit(bit))).collect()
            }
            Some(OpKind::ConstantClock(level)) => vec![Bit::constant(level == ClockLevel::High)],
            Some(OpKind::Wire { .. } | OpKind::Bitcast | OpKind::ToClock | OpKind::FromClock) => {
                operands.swap_remove(0)
            }
            Some(OpKind::ClockInverter) => vec![self.not(operands[0][0])],
            Some(OpKind::Extract { low_bit }) => {
                let low = low_bit as usize;
                operands[0][low..low + value.width(self.api) as usize].to_vec()
            }
            Some(OpKind::Replicate) => {
                let word = operands[0].iter().copied().cycle();
                word.take(value.width(self.api) as usize).collect()
            }
            Some(OpKind::Concat) => operands.into_iter().rev().flatten().collect(),
            Some(OpKind::And) => bitwise(self, Gate::And),
            Some(OpKind::Or) => bitwise(self, Gate::Or),
            Some(OpKind::Xor) => bitwise(self, Gate::Xor),
            Some(OpKind::Mux) => self.mux(operands[0][0], &operands[1], &operands[2]),
            Some(OpKind::ICmp(Predicate::Eq)) => {
                vec![self.equal(&operands[0], &operands[1])]
            }
            Some(OpKind::ICmp(Predicate::Ne)) => {
                let equal = self.equal(&operands[0], &operands[1]);
                vec![self.not(equal)]
            }
            Some(OpKind::MemoryRead(read)) => {
                let address = self.address(read.address)?;
                self.stored(address)
            }
            _ => {
                return Err(MemoryComplaint::Operation {
                    operation: operation.name().to_owned(),
                })
            }
        };
        self.known.insert(value, Some(word.clone()));
        Ok(word)
    }

    /// The word at an address, which all reads of the address share.
    fn stored(&mut self, address: InputId) -> Word {
        let first = Gate::Stored { address, bit: 0 };
        let known = self.gates.gates.iter().position(|gate| *gate == first);
        if let Some(first) = known {
            (0..self.gates.width)
                .map(|bit| Bit(first as u32 + bit))
                .collect()
        } else {
            let bits = 0..self.gates.width;
            bits.map(|bit| self.add(Gate::Stored { address, bit }))
                .collect()
        }
    }

    fn equal(&mut self, left: &[Bit], right: &[Bit]) -> Bit {
        let inputs = [left, right].map(|side| self.gates.whole_input(side));
        if let [Some(left), Some(right)] = inputs {
            let known = self.gates.comparisons();
            let mut known =
                known.filter(|(_, sides)| [[left, right], [right, left]].contains(sides));
            if let Some((bit, _)) = known.next() {
                return bit;
            }
            drop(known);
            return self.add(Gate::Equal { left, right });
        }
        let same = left
            .iter()
            .zip(right)
            .map(|(left, right)| match (*left, *right) {
                (Bit::HIGH, other) | (other, Bit::HIGH) => other,
                (Bit::LOW, other) | (other, Bit::LOW) => self.not(other),
                (left, right) => {
                    let differs = self.add(Gate::Xor(left, right));
                    self.not(differs)
                }
            });
        let same: Word = same.collect();
        self.all(same)
    }
}
