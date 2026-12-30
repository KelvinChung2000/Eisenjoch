use std::collections::BTreeMap;

use num_bigint::BigUint;

use super::cell::{
    without_covered, ClockEdge, ClockPin, PortGroup, PortPins, PortVariant, ReadDuringWrite,
    ReadKind, ReadPins, RegisterValue, ResetGate, Shown, SyncOutput, SyncReset, WritePins,
};
use super::error::MemoryComplaint;
use super::gates::{Bit, HeldWord, InputId, Values, Word};
use super::ports::{Module, Port, Read, Setting, Write};
use crate::description::source::InputKind;

/// The option bits of a port, of which the reader tries out all values.
const MAX_OPTION_BITS: u32 = 6;

/// A parameter that sets the start of registers or of the words, with the value that the
/// module has.
#[derive(Debug)]
pub(super) struct Start {
    pub(super) name: String,
    pattern: BigUint,
}

impl Start {
    /// The width of the pattern that a value repeats. No depth and no width of a memory
    /// divides it.
    const PATTERN_WIDTH: u64 = 509;
    /// The width of a value, which is more than the bits of any memory cell.
    const WIDTH: u64 = 1 << 20;

    /// The parameter with the number `place`. The bits of its value show no order, and the
    /// lowest one is set.
    pub(super) fn new(name: &str, place: usize) -> Self {
        let words = Self::PATTERN_WIDTH.div_ceil(64) as usize;
        let halves = (0..words).flat_map(|word| {
            let seed = (place * words + word + 1) as u64;
            let mixed = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let mixed = (mixed ^ mixed >> 31).wrapping_mul(0x94d0_49bb_1331_11eb);
            [mixed as u32, (mixed >> 32) as u32]
        });
        let mask = (BigUint::from(1_u32) << Self::PATTERN_WIDTH) - 1_u32;
        Self {
            name: name.to_owned(),
            pattern: BigUint::new(halves.collect()) & mask | BigUint::from(1_u32),
        }
    }

    /// The value as Verilog text.
    pub(super) fn value(&self) -> String {
        let count = Self::WIDTH.div_ceil(Self::PATTERN_WIDTH);
        format!("{{{count}{{{}'h{:x}}}}}", Self::PATTERN_WIDTH, self.pattern)
    }

    /// Whether the bits are the lowest ones of the value.
    fn is(&self, bits: impl IntoIterator<Item = Option<bool>>) -> bool {
        let mut bits = (0..).zip(bits);
        bits.all(|(at, bit)| bit == Some(self.pattern.bit(at % Self::PATTERN_WIDTH)))
    }
}

/// The start parameters that a cell uses. A small shape cannot tell them apart, so what a
/// larger one shows holds for all.
#[derive(Debug, Default)]
pub(super) struct Starts {
    /// By the output.
    registers: BTreeMap<String, String>,
    contents: Option<String>,
}

impl Starts {
    pub(super) fn uses(&self, parameter: &str) -> bool {
        let mut used = self.registers.values().chain(&self.contents);
        used.any(|name| name == parameter)
    }
}

/// What a module of one shape does.
#[derive(Debug)]
pub(super) struct Behaviour {
    /// The bits of a word that one write enable covers.
    pub(super) lane: u32,
    pub(super) shared_clocks: usize,
    pub(super) groups: Vec<PortGroup>,
    pub(super) contents: Option<String>,
}

pub(super) struct Reader<'e> {
    pub(super) module: &'e Module,
    pub(super) starts: &'e [Start],
    pub(super) known: &'e mut Starts,
}

/// A port with its variants, before ports that do the same are joined.
struct ReadPort {
    pins: PortPins,
    variants: Vec<PortVariant>,
}

impl Reader<'_> {
    pub(super) fn read(&mut self) -> Result<Behaviour, MemoryComplaint> {
        let ports = self.module.ports()?;
        let clocks = ports.iter().filter_map(|port| port.clock);
        let clocks: Vec<_> = clocks.map(|clock| clock.pin).collect();
        let is_shared = |pin: &InputId| clocks.iter().filter(|clock| *clock == pin).count() > 1;
        let mut shared: Vec<_> = clocks.iter().copied().filter(is_shared).collect();
        shared.sort();
        shared.dedup();
        let mut read = Vec::new();
        for at in 0..ports.len() {
            read.push(self.port(&ports, at, &shared)?);
        }
        self.check_parameters(&read)?;
        let writes = ports.iter().filter_map(|port| port.write.as_ref());
        let lanes = writes.map(|write| self.module.gates.input(write.lanes).width);
        Ok(Behaviour {
            lane: self.module.gates.width / lanes.max().unwrap_or(1),
            shared_clocks: shared.len(),
            groups: grouped(&read),
            contents: self.contents()?,
        })
    }

    /// Finds the parameter that gives the words their start.
    fn contents(&mut self) -> Result<Option<String>, MemoryComplaint> {
        let Some(contents) = &self.module.gates.contents else {
            return Ok(None);
        };
        let starts = self.starts.iter();
        let matching = starts.filter(|start| start.is(contents.iter().copied()));
        let matching: Vec<_> = matching.map(|start| &start.name).collect();
        let name = match (matching.as_slice(), &self.known.contents) {
            (matching, Some(known)) if matching.contains(&known) => known.clone(),
            ([name], None) => (*name).clone(),
            _ => return Err(MemoryComplaint::Contents),
        };
        Ok(Some(self.known.contents.insert(name).clone()))
    }

    fn port(
        &mut self,
        ports: &[Port<'_>],
        at: usize,
        shared: &[InputId],
    ) -> Result<ReadPort, MemoryComplaint> {
        let port = &ports[at];
        let module = self.module;
        let options: Vec<_> = port
            .options
            .iter()
            .map(|option| module.gates.input(*option))
            .collect();
        if options.iter().map(|option| option.width).sum::<u32>() > MAX_OPTION_BITS {
            return Err(MemoryComplaint::ManyOptions {
                address: module.name(port.address),
                limit: MAX_OPTION_BITS,
            });
        }
        let start = self.start(port)?;
        let mut reset_value = None;
        let mut variants = Vec::new();
        let values = options.iter().fold(vec![Vec::new()], |values, option| {
            let longer = values.iter().flat_map(|values: &Vec<u32>| {
                (0..1 << option.width).map(|value| [values.as_slice(), &[value]].concat())
            });
            longer.collect()
        });
        for values in values {
            let bits = options.iter().zip(&values).flat_map(|(option, value)| {
                (0..option.width).map(move |bit| {
                    let is_set = value >> bit & 1 == 1;
                    (option.bit(bit), if is_set { Bit::HIGH } else { Bit::LOW })
                })
            });
            let situation = Situation {
                module,
                port,
                options: bits.collect(),
            };
            if let Some(write) = &port.write {
                situation.check_write(write)?;
            }
            let read = match &port.read {
                Some(read) => Some(situation.read(read, start, &mut reset_value)?),
                None => None,
            };
            let is_clocked = read != Some(ReadKind::Asynchronous) || port.write.is_some();
            let shown = ports.iter().map(|reader| situation.shown(reader));
            variants.push(PortVariant {
                options: values,
                clock: port.clock.filter(|_| is_clocked).map(|clock| ClockPin {
                    edge: match clock.rises {
                        true => ClockEdge::Rising,
                        false => ClockEdge::Falling,
                    },
                    shared: shared.iter().position(|pin| *pin == clock.pin),
                }),
                read,
                shown: shown.collect(),
            });
        }
        let name = |input: Option<InputId>| input.map(|input| module.name(input));
        let pins = PortPins {
            address: module.name(port.address),
            clock: name(port.clock.map(|clock| clock.pin)),
            enable: name(port.enable),
            write: port.write.as_ref().map(|write| WritePins {
                data: module.name(write.data),
                enables: module.name(write.lanes),
            }),
            read: port.read.as_ref().map(|read| ReadPins {
                data: read.output.to_owned(),
                enable: name(read.enable),
                reset: name(port.reset),
                reset_value: name(reset_value),
                start: self.known.registers.get(read.output).cloned(),
            }),
            options: options.iter().map(|option| option.name.clone()).collect(),
        };
        Ok(ReadPort { pins, variants })
    }

    /// Finds the parameter that gives the start of the output register.
    fn start(&mut self, port: &Port<'_>) -> Result<RegisterValue, MemoryComplaint> {
        let Some((read, register)) = port.registered() else {
            return Ok(RegisterValue::Undefined);
        };
        let Some(start) = &register.start else {
            return Ok(RegisterValue::Undefined);
        };
        let start = start.value();
        if start == BigUint::ZERO {
            return Ok(RegisterValue::Zero);
        }
        let bits = || (0..u64::from(self.module.gates.width)).map(|bit| Some(start.bit(bit)));
        let matching = self.starts.iter().filter(|known| known.is(bits()));
        let matching: Vec<_> = matching.map(|known| &known.name).collect();
        let known = self.known.registers.get(read.output);
        match (matching.as_slice(), known) {
            (matching, Some(known)) if matching.contains(&known) => {}
            ([name], None) => {
                self.known
                    .registers
                    .insert(read.output.to_owned(), (*name).clone());
            }
            ([_, _, ..], None) => {
                return Err(MemoryComplaint::NarrowStart {
                    output: read.output.to_owned(),
                })
            }
            _ => {
                return Err(MemoryComplaint::Start {
                    output: read.output.to_owned(),
                })
            }
        }
        Ok(RegisterValue::Any)
    }

    /// A cell needs a value for each parameter, so each one belongs to a port.
    fn check_parameters(&self, ports: &[ReadPort]) -> Result<(), MemoryComplaint> {
        let inputs = (0..).map(InputId).zip(&self.module.kinds);
        for (input, _) in inputs.filter(|(_, kind)| **kind == InputKind::Parameter) {
            let name = self.module.name(input);
            let is_used = ports.iter().any(|port| {
                let value = port
                    .pins
                    .read
                    .as_ref()
                    .and_then(|read| read.reset_value.as_ref());
                port.pins.options.contains(&name) || value == Some(&name)
            });
            if !is_used {
                return Err(MemoryComplaint::Unused { input: name });
            }
        }
        Ok(())
    }
}

/// A port with values for its options.
struct Situation<'e, 'g> {
    module: &'e Module,
    port: &'e Port<'g>,
    options: Vec<Setting>,
}

impl Situation<'_, '_> {
    /// Computes the module while no ports meet. The later settings win.
    fn evaluate(&self, settings: &[Vec<Setting>]) -> Values {
        let mut all = self.module.meeting(None);
        all.extend(self.options.iter().chain(settings.iter().flatten()));
        self.module.gates.evaluate(all)
    }

    fn enabled(&self) -> Vec<Setting> {
        self.module.set(self.port.enables(), Bit::HIGH)
    }

    fn reset(&self, value: Bit) -> Vec<Setting> {
        self.module.set(self.port.reset, value)
    }

    /// Sets the write enables of the lanes for which `writes` holds.
    fn lanes(&self, write: &Write, writes: impl Fn(u32) -> bool) -> Vec<Setting> {
        let lanes = self.module.gates.input(write.lanes);
        let bits = lanes.bits().zip(0..);
        bits.map(|(bit, lane)| (bit, if writes(lane) { Bit::HIGH } else { Bit::LOW }))
            .collect()
    }

    /// Each lane needs its own enable and nothing beyond the enable of the port.
    fn check_write(&self, write: &Write) -> Result<(), MemoryComplaint> {
        let lanes = self.module.gates.input(write.lanes);
        let is_uneven = !self.module.gates.width.is_multiple_of(lanes.width);
        let size = (self.module.gates.width / lanes.width) as usize;
        let ready = [self.enabled(), self.reset(Bit::LOW)].concat();
        let is_written = self
            .evaluate(&[ready, self.lanes(write, |_| true)])
            .are(&write.gates, Bit::HIGH);
        let has_lanes = lanes.bits().enumerate().all(|(lane, bit)| {
            let values = self.evaluate(&[vec![(bit, Bit::LOW)]]);
            let mut gates = write.gates.iter().enumerate();
            gates.all(|(at, gate)| (values.of(*gate) == Some(Bit::LOW)) == (at / size == lane))
        });
        match is_uneven || !is_written || !has_lanes {
            true => Err(MemoryComplaint::Control {
                input: lanes.name.clone(),
                address: self.module.name(self.port.address),
            }),
            false => Ok(()),
        }
    }

    fn read(
        &self,
        read: &Read<'_>,
        start: RegisterValue,
        reset_value: &mut Option<InputId>,
    ) -> Result<ReadKind, MemoryComplaint> {
        let values = self.evaluate(&[]);
        if self.module.is_stored(&values, read.word, self.port.address) {
            return Ok(ReadKind::Asynchronous);
        }
        let Some(register) = read
            .register
            .filter(|register| values.show(read.word, &register.held))
        else {
            return Err(MemoryComplaint::Output {
                output: read.output.to_owned(),
                width: self.module.gates.width,
            });
        };
        let quiet = match &self.port.write {
            Some(write) => self.lanes(write, |_| false),
            None => Vec::new(),
        };
        let values = self.evaluate(&[self.enabled(), self.reset(Bit::LOW), quiet]);
        if !self
            .module
            .is_stored(&values, &register.next, self.port.address)
        {
            return Err(MemoryComplaint::Idle {
                output: read.output.to_owned(),
                address: self.module.name(self.port.address),
            });
        }
        let reset = match self.port.reset {
            Some(_) => Some(self.sync_reset(read, register, reset_value)?),
            None => None,
        };
        Ok(ReadKind::Synchronous(SyncOutput {
            during_write: match &self.port.write {
                Some(write) => self.during_write(write, register),
                None => ReadDuringWrite::Undefined,
            },
            start,
            reset,
        }))
    }

    fn sync_reset(
        &self,
        read: &Read<'_>,
        register: &HeldWord,
        reset_value: &mut Option<InputId>,
    ) -> Result<SyncReset, MemoryComplaint> {
        let reset = |enables: Vec<Setting>| self.evaluate(&[enables, self.reset(Bit::HIGH)]);
        let value = |values: &Values| {
            let word: Option<Word> = register.next.iter().map(|bit| values.of(*bit)).collect();
            let word = word?;
            if word.iter().all(|bit| *bit == Bit::LOW) {
                return Some(RegisterValue::Zero);
            }
            let input = self.module.gates.whole_input(&word)?;
            (self.module.kinds[input.0] == InputKind::Parameter).then_some(RegisterValue::Any)
        };
        let values = reset(self.enabled());
        let known = value(&values).ok_or_else(|| MemoryComplaint::ResetValue {
            output: read.output.to_owned(),
        })?;
        if known == RegisterValue::Any {
            let word: Option<Word> = register.next.iter().map(|bit| values.of(*bit)).collect();
            *reset_value = word.and_then(|word| self.module.gates.whole_input(&word));
        }
        let holds = |enable: InputId| {
            let mut enables = self.enabled();
            enables.extend(self.module.set([enable], Bit::LOW));
            reset(enables).show(&register.next, &register.held)
        };
        let blocks_write = self.port.write.as_ref().is_some_and(|write| {
            let values = self.evaluate(&[self.reset(Bit::HIGH)]);
            values.are(&write.gates, Bit::LOW)
        });
        Ok(SyncReset {
            value: known,
            gate: match (read.enable, self.port.enable) {
                (Some(enable), _) if holds(enable) => ResetGate::ReadEnable,
                (_, Some(enable)) if holds(enable) => ResetGate::PortEnable,
                _ => ResetGate::None,
            },
            blocks_write,
        })
    }

    fn during_write(&self, write: &Write, register: &HeldWord) -> ReadDuringWrite {
        let ready = [self.enabled(), self.reset(Bit::LOW)].concat();
        let found = self.found(&ready, write, &register.next, self.port.address);
        let holds = |lanes: Vec<Setting>| {
            let values = self.evaluate(&[ready.clone(), lanes]);
            values.show(&register.next, &register.held)
        };
        let lanes = self.module.gates.input(write.lanes);
        match found {
            Found::New => ReadDuringWrite::New,
            Found::NewWord => ReadDuringWrite::NewOnly,
            Found::Old => ReadDuringWrite::Old,
            Found::Other if lanes.bits().all(|lane| holds(vec![(lane, Bit::HIGH)])) => {
                ReadDuringWrite::NoChange
            }
            Found::Other => ReadDuringWrite::Undefined,
        }
    }

    /// What a read of `reader` finds where this port writes.
    fn shown(&self, reader: &Port<'_>) -> Shown {
        let Some((_, register)) = reader.registered() else {
            return Shown::Undefined;
        };
        let collision = self.module.collision(self.port, reader);
        let Some((write, ready)) = self.port.write.as_ref().zip(collision) else {
            return Shown::Undefined;
        };
        match self.found(&ready, write, &register.next, reader.address) {
            Found::New => Shown::New,
            Found::Old => Shown::Old,
            Found::NewWord | Found::Other => Shown::Undefined,
        }
    }

    /// Tries a write of all lanes, and writes of every other lane.
    fn found(&self, ready: &[Setting], write: &Write, next: &[Bit], address: InputId) -> Found {
        let input = self.module.gates.input(write.lanes);
        let size = self.module.gates.width / input.width;
        let data = self.module.gates.input(write.data);
        let shows = |writes: &dyn Fn(u32) -> bool| {
            let values = self.evaluate(&[ready.to_vec(), self.lanes(write, writes)]);
            let (mut is_new, mut is_old) = (true, true);
            for (at, bit) in (0..).zip(next) {
                let value = values.of(*bit);
                let old = value.is_some_and(|value| self.module.gates.stores(value, address, at));
                is_old &= old;
                is_new &= match writes(at / size) {
                    true => value == Some(data.bit(at)),
                    false => old,
                };
            }
            (is_new, is_old)
        };
        let whole = shows(&|_| true);
        let halves = [0, 1].map(|half| shows(&move |lane| lane % 2 == half));
        match whole {
            (true, _) if halves.iter().all(|(is_new, _)| *is_new) => Found::New,
            (true, _) => Found::NewWord,
            (_, true) if halves.iter().all(|(_, is_old)| *is_old) => Found::Old,
            _ => Found::Other,
        }
    }
}

/// What a read finds in the lanes of a write.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Found {
    New,
    /// The new value if the write takes all lanes.
    NewWord,
    Old,
    Other,
}

/// Joins the ports that do the same. A group promises what all of its ports promise.
fn grouped(ports: &[ReadPort]) -> Vec<PortGroup> {
    let is_same = |left: &ReadPort, right: &ReadPort| {
        let plain = |port: &ReadPort| {
            let variants = port.variants.iter().cloned();
            let variants = variants.map(|variant| PortVariant {
                shown: Vec::new(),
                ..variant
            });
            variants.collect::<Vec<_>>()
        };
        left.pins.form() == right.pins.form() && plain(left) == plain(right)
    };
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for (at, port) in ports.iter().enumerate() {
        match groups
            .iter_mut()
            .find(|group| is_same(&ports[group[0]], port))
        {
            Some(group) => group.push(at),
            None => groups.push(vec![at]),
        }
    }
    let shown = |writers: &[usize], variant: usize, readers: &[usize]| {
        let pairs = writers
            .iter()
            .flat_map(|writer| readers.iter().map(move |reader| (writer, reader)));
        let pairs = pairs.filter(|(writer, reader)| writer != reader);
        let mut shown =
            pairs.map(|(writer, reader)| ports[*writer].variants[variant].shown[*reader]);
        let first = shown.next().unwrap_or(Shown::Undefined);
        match shown.all(|other| other == first) {
            true => first,
            false => Shown::Undefined,
        }
    };
    let joined = groups.iter().map(|group| {
        let variants = ports[group[0]].variants.iter().enumerate();
        let variants = variants.map(|(at, variant)| PortVariant {
            shown: groups
                .iter()
                .map(|readers| shown(group, at, readers))
                .collect(),
            ..variant.clone()
        });
        PortGroup {
            ports: group.iter().map(|port| ports[*port].pins.clone()).collect(),
            variants: without_covered(variants.collect()),
        }
    });
    joined.collect()
}
