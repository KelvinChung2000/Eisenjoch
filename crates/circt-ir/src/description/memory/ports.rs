use super::error::MemoryComplaint;
use super::gates::{Bit, Clock, Gates, HeldWord, InputId, Values, Word};

/// Where the map file has an input of the description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InputKind {
    Port,
    /// The cell gets the value as a parameter.
    Parameter,
    /// The map file lacks the input. Nobody knows its value.
    Unknown,
}

/// What reads or writes the memory at one address.
#[derive(Debug)]
pub(super) struct Port<'g> {
    pub(super) address: InputId,
    pub(super) clock: Option<Clock>,
    pub(super) enable: Option<InputId>,
    pub(super) write: Option<Write>,
    pub(super) read: Option<Read<'g>>,
    pub(super) reset: Option<InputId>,
    pub(super) options: Vec<InputId>,
}

#[derive(Debug)]
pub(super) struct Write {
    pub(super) data: InputId,
    pub(super) lanes: InputId,
    /// The condition under which each bit is written.
    pub(super) gates: Word,
}

#[derive(Debug)]
pub(super) struct Read<'g> {
    pub(super) output: &'g str,
    pub(super) word: &'g [Bit],
    pub(super) register: Option<&'g HeldWord>,
    /// Holds the output, but does not block the write.
    pub(super) enable: Option<InputId>,
}

/// The gates of a description, and what the map file makes of its inputs.
#[derive(Debug)]
pub(super) struct Module {
    pub(super) gates: Gates,
    pub(super) kinds: Vec<InputKind>,
}

pub(super) type Setting = (Bit, Bit);

/// The inputs that control a port, by what they do.
#[derive(Default)]
struct Controls {
    lanes: Vec<InputId>,
    enables: Vec<InputId>,
    write_enables: Vec<InputId>,
    read_enables: Vec<InputId>,
    resets: Vec<InputId>,
}

impl Module {
    /// The ports in the order of their addresses.
    pub(super) fn ports(&self) -> Result<Vec<Port<'_>>, MemoryComplaint> {
        let mut ports = self.writes()?;
        for (output, word) in &self.gates.outputs {
            self.add_read(output, word, &mut ports)?;
        }
        ports.sort_by_key(|port| port.address);
        for port in &mut ports {
            self.find_controls(port)?;
        }
        self.assign_options(&mut ports)?;
        self.check_shared(&ports)?;
        self.check_used()?;
        Ok(ports)
    }

    pub(super) fn name(&self, input: InputId) -> String {
        self.gates.input(input).name.clone()
    }

    /// Sets all bits of an input.
    pub(super) fn set(&self, input: impl IntoIterator<Item = InputId>, value: Bit) -> Vec<Setting> {
        let inputs = input.into_iter();
        let bits = inputs.flat_map(|input| self.gates.input(input).bits());
        bits.map(|bit| (bit, value)).collect()
    }

    /// Lets the addresses of two ports meet, and keeps all others apart.
    pub(super) fn meeting(&self, ports: Option<[InputId; 2]>) -> Vec<Setting> {
        let comparisons = self.gates.comparisons();
        let settings = comparisons.map(|(bit, [left, right])| {
            let meets = [[left, right], [right, left]].map(Some).contains(&ports);
            (bit, if meets { Bit::HIGH } else { Bit::LOW })
        });
        settings.collect()
    }

    /// Whether `word` is the word that the memory holds at `address`.
    pub(super) fn is_stored(&self, values: &Values, word: &[Bit], address: InputId) -> bool {
        let mut bits = (0..).zip(word);
        bits.all(|(at, bit)| {
            (values.of(*bit)).is_some_and(|value| self.gates.stores(value, address, at))
        })
    }

    /// Joins the writes with one address and one clock into a port.
    fn writes(&self) -> Result<Vec<Port<'_>>, MemoryComplaint> {
        let mut known = Vec::new();
        for write in &self.gates.writes {
            if !known.contains(&(write.address, write.clock)) {
                known.push((write.address, write.clock));
            }
        }
        let values = self.gates.evaluate(Vec::new());
        let ports = known.into_iter().map(|(address, clock)| {
            let writes = self.gates.writes.iter();
            let writes = writes.filter(|write| (write.address, write.clock) == (address, clock));
            let writes: Vec<_> = writes.collect();
            let bits = (0..self.gates.width as usize).map(|bit| {
                let mut writes =
                    (writes.iter()).filter(|write| values.of(write.enables[bit]) != Some(Bit::LOW));
                match (writes.next(), writes.next()) {
                    (Some(write), None) => Some((write.data[bit], write.enables[bit])),
                    _ => None,
                }
            });
            let word = bits.collect::<Option<(Word, Word)>>();
            let word = word.and_then(|(data, gates)| Some((self.gates.whole_input(&data)?, gates)));
            let (data, gates) = word.ok_or_else(|| MemoryComplaint::WriteData {
                address: self.name(address),
            })?;
            Ok(Port {
                address,
                clock: Some(clock),
                enable: None,
                write: Some(Write {
                    data,
                    lanes: data,
                    gates,
                }),
                read: None,
                reset: None,
                options: Vec::new(),
            })
        });
        ports.collect()
    }

    /// Finds the address and the register behind an output, and gives the read to the
    /// write with the same address.
    fn add_read<'g>(
        &'g self,
        output: &'g str,
        word: &'g [Bit],
        ports: &mut Vec<Port<'g>>,
    ) -> Result<(), MemoryComplaint> {
        let failure = || MemoryComplaint::Output {
            output: output.to_owned(),
            width: self.gates.width,
        };
        let values = self.gates.evaluate(self.meeting(None));
        let shown = self.gates.dependencies(word, &[], &values);
        let register = match shown.registers.as_slice() {
            [] => None,
            [register] => Some(&self.gates.registers[*register]),
            _ => return Err(failure()),
        };
        let mut roots = word.to_vec();
        roots.extend(register.iter().flat_map(|register| &register.next));
        let found = self.gates.dependencies(&roots, &[], &values);
        let has_one_register = found.registers == shown.registers;
        let &[address] = found.addresses.as_slice() else {
            return Err(failure());
        };
        if word.len() != self.gates.width as usize || !has_one_register {
            return Err(failure());
        }
        let clock = register.map(|register| register.clock);
        let read = Some(Read {
            output,
            word,
            register,
            enable: None,
        });
        match ports.iter_mut().find(|port| port.address == address) {
            Some(port) if port.read.is_none() && (clock.is_none() || clock == port.clock) => {
                port.read = read;
            }
            Some(_) => {
                return Err(MemoryComplaint::SharedInput {
                    input: self.name(address),
                })
            }
            None => ports.push(Port {
                address,
                clock,
                enable: None,
                write: None,
                read,
                reset: None,
                options: Vec::new(),
            }),
        }
        Ok(())
    }

    /// An unknown value may reach an output, but decides nothing.
    fn checked(&self, controls: Vec<InputId>) -> Result<Vec<InputId>, MemoryComplaint> {
        let mut unknown = controls.iter();
        match unknown.find(|input| self.kinds[input.0] == InputKind::Unknown) {
            Some(input) => Err(MemoryComplaint::UnknownControl {
                input: self.name(*input),
            }),
            None => Ok(controls),
        }
    }

    fn find_controls(&self, port: &mut Port<'_>) -> Result<(), MemoryComplaint> {
        let gates = port.write.as_ref().map(|write| write.gates.clone());
        let register = port.read.as_ref().and_then(|read| read.register);
        let shown = port.read.iter().flat_map(|read| read.word);
        let next = register.iter().flat_map(|register| &register.next);
        let shown: Word = shown.chain(next).copied().collect();
        let values = self.gates.evaluate(self.meeting(None));
        let found = (self.gates).dependencies(&shown, gates.as_deref().unwrap_or(&[]), &values);
        let mut controls = Controls::default();
        for input in self.checked(found.control)? {
            match self.kinds[input.0] {
                InputKind::Parameter => port.options.push(input),
                _ if self.gates.input(input).width > 1 => controls.lanes.push(input),
                _ => {
                    let values = self.gates.evaluate(
                        (self.meeting(None).into_iter()).chain(self.set([input], Bit::LOW)),
                    );
                    let blocks = (gates.as_ref()).map(|gates| values.are(gates, Bit::LOW));
                    let holds =
                        register.map(|register| values.show(&register.next, &register.held));
                    let known = match (blocks, holds) {
                        (Some(true), Some(false)) => &mut controls.write_enables,
                        (Some(false), Some(true)) => &mut controls.read_enables,
                        (Some(true), _) | (None, Some(true)) => &mut controls.enables,
                        _ => &mut controls.resets,
                    };
                    known.push(input);
                }
            }
        }
        let Controls {
            mut lanes,
            mut enables,
            write_enables,
            mut read_enables,
            mut resets,
        } = controls;
        lanes.extend(write_enables);
        enables.sort();
        if let Some(write) = &mut port.write {
            if lanes.is_empty() && register.is_none() {
                lanes.extend(enables.pop());
            }
            write.lanes = lanes.pop().ok_or_else(|| MemoryComplaint::NoWriteEnable {
                address: self.name(port.address),
            })?;
        }
        port.enable = enables.pop();
        if register.is_some() {
            port.reset = resets.pop();
        }
        if let Some(read) = &mut port.read {
            read.enable = read_enables.pop();
        }
        let rest = [lanes, enables, read_enables, resets].concat();
        match rest.first() {
            Some(input) => Err(MemoryComplaint::Control {
                input: self.name(*input),
                address: self.name(port.address),
            }),
            None => Ok(()),
        }
    }

    /// Gives an option that changes only what other ports read to the port that writes.
    fn assign_options(&self, ports: &mut [Port<'_>]) -> Result<(), MemoryComplaint> {
        for writer in 0..ports.len() {
            for reader in 0..ports.len() {
                let register = ports[reader].read.as_ref().and_then(|read| read.register);
                let (Some(register), true) = (register, writer != reader) else {
                    continue;
                };
                let Some(settings) = self.collision(&ports[writer], &ports[reader]) else {
                    continue;
                };
                let values = self.gates.evaluate(settings);
                let found = self.gates.dependencies(&register.next, &[], &values);
                for input in self.checked(found.control)? {
                    let is_option = self.kinds[input.0] == InputKind::Parameter;
                    if is_option && !ports.iter().any(|port| port.options.contains(&input)) {
                        ports[writer].options.push(input);
                    }
                }
            }
        }
        for port in ports {
            port.options.sort();
        }
        Ok(())
    }

    /// The situation in which one port writes all lanes where another one only reads.
    pub(super) fn collision(&self, writer: &Port<'_>, reader: &Port<'_>) -> Option<Vec<Setting>> {
        let write = writer.write.as_ref()?;
        let mut settings = self.meeting(Some([writer.address, reader.address]));
        settings.extend(self.set(reader.write.iter().map(|write| write.lanes), Bit::LOW));
        settings.extend(self.set(writer.reset.into_iter().chain(reader.reset), Bit::LOW));
        settings.extend(self.set(writer.enable.into_iter().chain([write.lanes]), Bit::HIGH));
        settings.extend(self.set(reader.enables(), Bit::HIGH));
        Some(settings)
    }

    /// Each input has one use, except for a clock.
    fn check_shared(&self, ports: &[Port<'_>]) -> Result<(), MemoryComplaint> {
        let mut used = Vec::new();
        for input in ports.iter().flat_map(Port::inputs) {
            if used.contains(&input) {
                return Err(match self.kinds[input.0] {
                    InputKind::Parameter => MemoryComplaint::SharedOption {
                        option: self.name(input),
                    },
                    _ => MemoryComplaint::SharedInput {
                        input: self.name(input),
                    },
                });
            }
            used.push(input);
        }
        Ok(())
    }

    /// Each input changes something.
    fn check_used(&self) -> Result<(), MemoryComplaint> {
        let outputs = self.gates.outputs.iter().map(|(_, word)| word);
        let registers = self.gates.registers.iter().map(|register| &register.next);
        let writes = self.gates.writes.iter();
        let writes = writes.flat_map(|write| [&write.data, &write.enables]);
        let roots: Word = outputs
            .chain(registers)
            .chain(writes)
            .flatten()
            .copied()
            .collect();
        let found = self
            .gates
            .dependencies(&roots, &[], &self.gates.evaluate(Vec::new()));
        let writes = self.gates.writes.iter();
        let writes = writes.flat_map(|write| [write.address, write.clock.pin]);
        let clocks = self
            .gates
            .registers
            .iter()
            .map(|register| register.clock.pin);
        let used: Vec<_> = [found.data, found.control, found.addresses].concat();
        let used: Vec<_> = used.into_iter().chain(writes).chain(clocks).collect();
        let mut inputs = (0..self.gates.inputs.len()).map(InputId);
        match inputs.find(|input| !used.contains(input)) {
            Some(input) => Err(MemoryComplaint::Unused {
                input: self.name(input),
            }),
            None => Ok(()),
        }
    }
}

impl Port<'_> {
    /// The inputs without which the output holds.
    pub(super) fn enables(&self) -> impl Iterator<Item = InputId> {
        let read = self.read.as_ref().and_then(|read| read.enable);
        self.enable.into_iter().chain(read)
    }

    /// The read through a register.
    pub(super) fn registered(&self) -> Option<(&Read<'_>, &HeldWord)> {
        let read = self.read.as_ref()?;
        Some((read, read.register?))
    }

    fn inputs(&self) -> impl Iterator<Item = InputId> + '_ {
        let write = self
            .write
            .iter()
            .flat_map(|write| [write.data, write.lanes]);
        let controls = self.enables().chain(self.reset).chain([self.address]);
        controls.chain(write).chain(self.options.iter().copied())
    }
}
