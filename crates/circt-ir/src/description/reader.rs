use std::collections::{BTreeSet, HashMap};

use super::datapath::{
    Arm, Control, Datapath, Effect, InputPort, Level, Node, NodeId, OutputPort, PathBit, PathWord,
    PortBit, PortId, RegisterNode, Role, Trigger,
};
use super::error::Complaint;
use super::evaluation::{Selects, Table, TooManyOptions};
use super::operator::Operator;
use super::options::{CellOption, OptionId};
use crate::ffi::Api;
use crate::operation::{Operation, Value};
use crate::view::{Direction, HwModule, OpKind, Register, Reset, ResetKind};
use crate::wiring::{Bit, Literal};

/// The options of a description, which are the inputs that the map file takes as
/// parameters.
pub(super) fn options_of(
    module: HwModule<'_>,
    is_option: impl Fn(&str) -> bool,
) -> Result<Vec<CellOption>, Complaint> {
    let ports = module.ports().into_iter();
    let ports = ports.filter(|port| port.direction == Direction::Input && is_option(port.name));
    let options = ports.map(|port| {
        let width = port.ty.width() as u32;
        let name = port.name.to_owned();
        match width <= CellOption::MAX_WIDTH {
            true => Ok(CellOption { name, width }),
            false => Err(Complaint::WideOption { port: name, width }),
        }
    });
    options.collect()
}

pub(super) fn read(module: HwModule<'_>, options: &[CellOption]) -> Result<Datapath, Complaint> {
    let api = module.operation().api;
    let mut selects = HashMap::new();
    let mut inputs = Vec::new();
    let mut ports = HashMap::new();
    let mut outputs = Vec::new();
    for port in module.ports() {
        let option = options.iter().position(|option| option.name == port.name);
        match (port.direction, option) {
            (Direction::Output, _) => outputs.push(port),
            (Direction::Input, Some(option)) => {
                selects.insert(port.value, OptionId(option));
            }
            (Direction::Input, None) => {
                ports.insert(port.value, PortId(inputs.len()));
                inputs.push(InputPort {
                    name: port.name.to_owned(),
                    width: port.ty.width() as u32,
                    role: Role::Data,
                });
            }
        }
    }
    let mut reader = Reader {
        api,
        selects: Selects::new(api, options, selects),
        ports,
        inputs,
        roles: HashMap::new(),
        nodes: Vec::new(),
        known: HashMap::new(),
        output: String::new(),
    };
    let mut read = Vec::new();
    for port in outputs {
        port.name.clone_into(&mut reader.output);
        read.push(OutputPort {
            name: port.name.to_owned(),
            word: reader.word(port.value, "hw.output")?,
        });
    }
    reader.assign_roles()?;
    Ok(Datapath {
        inputs: reader.inputs,
        outputs: read,
        nodes: reader.nodes,
    })
}

struct Reader<'d, 'm> {
    api: &'static Api,
    selects: Selects<'d, 'm>,
    ports: HashMap<Value<'m>, PortId>,
    inputs: Vec<InputPort>,
    roles: HashMap<PortId, Vec<Role>>,
    nodes: Vec<Node>,
    known: HashMap<Value<'m>, NodeId>,
    /// The output that the reader follows back.
    output: String,
}

impl<'m> Reader<'_, 'm> {
    /// The bits of a value that the op `reader` reads.
    fn word(&mut self, value: Value<'m>, reader: &str) -> Result<PathWord, Complaint> {
        let bits: Vec<_> = Bit::all(self.api, value).collect();
        bits.into_iter()
            .map(|bit| self.path_bit(bit, reader))
            .collect()
    }

    fn path_bit(&mut self, bit: Bit<'m>, reader: &str) -> Result<PathBit, Complaint> {
        let (value, index) = match bit {
            Bit::Constant(level) => return Ok(PathBit::Constant(level)),
            Bit::Signal { value, index } => (value, index),
        };
        if let Some(options) = self.selects.options_of(value) {
            let option = options
                .first()
                .map(|option| &self.selects.options[option.0]);
            return Err(Complaint::OptionAsData {
                port: option.map_or_else(String::new, |option| option.name.clone()),
                operation: reader.to_owned(),
            });
        }
        let node = self.node(value)?;
        Ok(PathBit::Node { node, index })
    }

    fn node(&mut self, value: Value<'m>) -> Result<NodeId, Complaint> {
        if let Some(id) = self.known.get(&value) {
            return Ok(*id);
        }
        let Some(operation) = value.defining_operation(self.api) else {
            return Ok(self.add(value, Node::Input(self.ports[&value])));
        };
        let operands = operation.operands();
        let kind = OpKind::read(operation).expect("a checked module has typed ops only");
        let node = match &kind {
            OpKind::Register(register) => return self.register(value, register),
            OpKind::Instance { name, module } if module.starts_with(HwModule::LATCH) => {
                self.latch(operation, name)?
            }
            OpKind::Mux | OpKind::ArrayGet => match self.choice(operation, &kind)? {
                Some(choice) => choice,
                None if kind == OpKind::Mux => self.operator(operation, Operator::Mux)?,
                None => return Err(self.refused(operation)),
            },
            OpKind::And | OpKind::Or => self.gate(operation, kind == OpKind::And)?,
            OpKind::MemoryRead(read) => return Err(self.memory(read.memory)),
            OpKind::MemoryReadWrite(port) => return Err(self.memory(port.memory)),
            kind => match Operator::of(kind) {
                Some(operator) if !operands.is_empty() => self.operator(operation, operator)?,
                _ => return Err(self.refused(operation)),
            },
        };
        Ok(self.add(value, node))
    }

    fn add(&mut self, value: Value<'m>, node: Node) -> NodeId {
        let id = NodeId(self.nodes.len());
        self.nodes.push(node);
        self.known.insert(value, id);
        id
    }

    fn refused(&self, operation: Operation<'m>) -> Complaint {
        Complaint::Operation {
            port: self.output.clone(),
            operation: operation.name().to_owned(),
        }
    }

    fn memory(&self, memory: Value<'m>) -> Complaint {
        let memory = memory.defining_operation(self.api).and_then(OpKind::read);
        Complaint::Memory {
            port: self.output.clone(),
            memory: match memory {
                Some(OpKind::Memory(memory)) => memory.label().to_owned(),
                _ => String::new(),
            },
        }
    }

    fn operator(
        &mut self,
        operation: Operation<'m>,
        operator: Operator,
    ) -> Result<Node, Complaint> {
        let operands = operation.operands().into_iter();
        let operands = operands.map(|operand| self.word(operand, operation.name()));
        Ok(Node::Operator {
            operator,
            operands: operands.collect::<Result<_, _>>()?,
            width: operation.results()[0].width(self.api),
        })
    }

    /// The values that `value` can have, or `None` if data decides as well.
    fn tabulate(&mut self, value: Value<'m>) -> Result<Option<Table>, Complaint> {
        let Some(options) = self.selects.options_of(value) else {
            return Ok(None);
        };
        let table = self.selects.tabulate(&options, value);
        let table = table.map_err(|TooManyOptions| Complaint::LargeSelect {
            port: self.output.clone(),
        })?;
        Ok(Some(table))
    }

    /// The mux as a node, if only options control it.
    fn choice(
        &mut self,
        operation: Operation<'m>,
        kind: &OpKind<'m>,
    ) -> Result<Option<Node>, Complaint> {
        let operands = operation.operands();
        let (select, arms) = match kind {
            OpKind::Mux => (operands[0], vec![operands[2], operands[1]]),
            _ => {
                let array = operands[0].defining_operation(self.api);
                let array = array.filter(|array| OpKind::read(*array) == Some(OpKind::ArrayCreate));
                let array = array.ok_or_else(|| self.refused(operation))?;
                (operands[1], array.operands().into_iter().rev().collect())
            }
        };
        let Some(table) = self.tabulate(select)? else {
            return Ok(None);
        };
        let mut chosen = Vec::new();
        for (index, when) in table {
            let index = index
                .iter()
                .rev()
                .fold(0, |index, bit| index << 1 | usize::from(*bit));
            let Some(arm) = arms.get(index) else {
                continue;
            };
            let word = self.word(*arm, operation.name())?;
            chosen.push(Arm { when, word });
        }
        Ok(Some(Node::Choice(chosen)))
    }

    /// A gate that an option opens or closes.
    fn gate(&mut self, operation: Operation<'m>, is_and: bool) -> Result<Node, Complaint> {
        let mut data = Vec::new();
        let mut open: Option<Table> = None;
        for operand in operation.operands() {
            match self.tabulate(operand)? {
                None => data.push(operand),
                Some(table) if open.is_none() => open = Some(table),
                Some(_) => return Err(self.refused(operation)),
            }
        }
        let ([data], Some(table)) = (data.as_slice(), open) else {
            return Err(self.refused(operation));
        };
        let word = self.word(*data, operation.name())?;
        let arms = table.into_iter().map(|(levels, when)| {
            let bits = levels.iter().zip(&word).map(|(level, bit)| match level {
                level if *level == is_and => *bit,
                level => PathBit::Constant(*level),
            });
            Arm {
                word: bits.collect(),
                when,
            }
        });
        Ok(Node::Choice(arms.collect()))
    }

    fn register(&mut self, held: Value<'m>, register: &Register<'m>) -> Result<NodeId, Complaint> {
        let width = held.width(self.api);
        let name = register.name.unwrap_or_default();
        let clock = Literal::of(self.api, Bit::of(self.api, register.clock, 0), true);
        let (clock_pin, active) = self.clock(clock, "clock", name)?;
        let id = self.add(held, Node::Input(clock_pin.port));
        let start = match &register.preset {
            Some(preset) => {
                let preset = preset.value();
                let bits = (0..width).map(|index| Level::Fixed(preset.bit(index.into())));
                bits.collect()
            }
            None => vec![Level::Unknown; width as usize],
        };
        let mut controls = Vec::new();
        if let Some(Reset {
            kind,
            signal,
            value,
        }) = register.reset
        {
            let when = Literal::of(self.api, Bit::of(self.api, signal, 0), true);
            let levels = self.levels(value)?;
            let levels = levels.ok_or_else(|| Complaint::VariableReset {
                register: name.to_owned(),
            })?;
            let is_asynchronous = kind == ResetKind::Asynchronous;
            controls.push(self.reset(when, levels, is_asynchronous, name)?);
        }
        let mut next = register.next;
        if let Some(enable) = register.enable {
            let when = Literal::of(self.api, Bit::of(self.api, enable, 0), true);
            controls.push(self.enable(when, name)?);
        }
        while let Some((when, high, low)) = self.data_mux(next) {
            let held: Vec<_> = Bit::all(self.api, held).collect();
            let is_held = |arm| Bit::all(self.api, arm).eq(held.iter().copied());
            if is_held(low) || is_held(high) {
                let (when, data) = match is_held(low) {
                    true => (when, high),
                    false => (when.negated(), low),
                };
                controls.push(self.enable(when, name)?);
                next = data;
            } else if let Some(levels) = self.levels(high)? {
                controls.push(self.reset(when, levels, false, name)?);
                next = low;
            } else if let Some(levels) = self.levels(low)? {
                controls.push(self.reset(when.negated(), levels, false, name)?);
                next = high;
            } else {
                break;
            }
        }
        let data = self.word(next, "seq.firreg")?;
        self.nodes[id.0] = Node::Register(RegisterNode {
            trigger: Trigger::Edge,
            clock: clock_pin,
            active,
            controls,
            data,
            start,
        });
        Ok(id)
    }

    fn latch(&mut self, latch: Operation<'m>, name: &str) -> Result<Node, Complaint> {
        let &[enable, data] = latch.operands().as_slice() else {
            unreachable!("a latch has an enable and data")
        };
        let clock = Literal::of(self.api, Bit::of(self.api, enable, 0), true);
        let (pin, active) = self.clock(clock, "enable", name)?;
        let data = self.word(data, "latch")?;
        Ok(Node::Register(RegisterNode {
            trigger: Trigger::Level,
            clock: pin,
            active,
            controls: Vec::new(),
            start: vec![Level::Unknown; data.len()],
            data,
        }))
    }

    /// The pin of a clock and the level that makes it act. An option can invert the pin.
    fn clock(
        &mut self,
        clock: Literal<'m>,
        role: &'static str,
        register: &str,
    ) -> Result<(PortBit, Level), Complaint> {
        let (clock, inverted) = match self.inverter(clock.bit) {
            Some((bit, option)) => {
                let levels = self.levels(option)?.into_iter().flatten().next();
                let inner = Literal::of(self.api, bit, clock.active);
                (inner, levels.unwrap_or(Level::Unknown))
            }
            None => (clock, Level::Fixed(false)),
        };
        let pin = self.pin(clock, role, register)?;
        self.note(pin.port, Role::Clock);
        let active = match (inverted, clock.active) {
            (Level::Fixed(inverted), active) => Level::Fixed(inverted != active),
            (Level::Chosen { high, low }, true) => Level::Chosen {
                high: low,
                low: high,
            },
            (inverted, _) => inverted,
        };
        Ok((pin, active))
    }

    /// The bit and the option of a gate that inverts the bit while the option is set.
    fn inverter(&mut self, output: Bit<'m>) -> Option<(Bit<'m>, Value<'m>)> {
        let Bit::Signal { value, index: 0 } = output else {
            return None;
        };
        let operation = value.defining_operation(self.api)?;
        if OpKind::read(operation)? != OpKind::Xor {
            return None;
        }
        let &[left, right] = operation.operands().as_slice() else {
            return None;
        };
        match [left, right].map(|operand| self.selects.options_of(operand).is_some()) {
            [true, false] => Some((Bit::of(self.api, right, 0), left)),
            [false, true] => Some((Bit::of(self.api, left, 0), right)),
            _ => None,
        }
    }

    /// The select and the arms of a mux that no option controls.
    fn data_mux(&mut self, value: Value<'m>) -> Option<(Literal<'m>, Value<'m>, Value<'m>)> {
        let operation = value.defining_operation(self.api)?;
        let &[select, high, low] = operation.operands().as_slice() else {
            return None;
        };
        let is_mux = OpKind::read(operation) == Some(OpKind::Mux);
        if !is_mux || self.selects.options_of(select).is_some() {
            return None;
        }
        let when = Literal::of(self.api, Bit::of(self.api, select, 0), true);
        Some((when, high, low))
    }

    fn enable(&mut self, when: Literal<'m>, register: &str) -> Result<Control, Complaint> {
        let pin = self.pin(when, "enable", register)?;
        self.note(
            pin.port,
            Role::Enable {
                active: when.active,
            },
        );
        Ok(Control {
            pin,
            effect: Effect::Enable,
        })
    }

    fn reset(
        &mut self,
        when: Literal<'m>,
        levels: Vec<Level>,
        is_asynchronous: bool,
        register: &str,
    ) -> Result<Control, Complaint> {
        let pin = self.pin(when, "reset", register)?;
        self.note(
            pin.port,
            Role::Reset {
                active: when.active,
            },
        );
        Ok(Control {
            pin,
            effect: Effect::Reset {
                levels,
                is_asynchronous,
            },
        })
    }

    /// The bits of a value that is constant once the options are, or `None`.
    fn levels(&mut self, value: Value<'m>) -> Result<Option<Vec<Level>>, Complaint> {
        let Some(table) = self.tabulate(value)? else {
            return Ok(None);
        };
        if let [(bits, _)] = table.as_slice() {
            return Ok(Some(bits.iter().copied().map(Level::Fixed).collect()));
        }
        let options: BTreeSet<_> = self.selects.options_of(value).unwrap_or_default();
        let too_many = |TooManyOptions| Complaint::LargeSelect {
            port: self.output.clone(),
        };
        let mut levels = Vec::new();
        for index in 0..value.width(self.api) {
            let bit = self.selects.tabulate_bit(&options, value, index);
            let [low, high] = bit.map_err(too_many)?;
            levels.push(match (low.never_holds(), high.never_holds()) {
                (true, _) => Level::Fixed(true),
                (_, true) => Level::Fixed(false),
                _ => Level::Chosen { high, low },
            });
        }
        Ok(Some(levels))
    }

    fn pin(
        &self,
        literal: Literal<'m>,
        role: &'static str,
        register: &str,
    ) -> Result<PortBit, Complaint> {
        let port = match literal.bit {
            Bit::Signal { value, index } => {
                let port = self.ports.get(&value);
                port.map(|port| PortBit { port: *port, index })
            }
            Bit::Constant(_) => None,
        };
        port.ok_or_else(|| Complaint::Control {
            role,
            register: register.to_owned(),
        })
    }

    fn note(&mut self, port: PortId, role: Role) {
        self.roles.entry(port).or_default().push(role);
    }

    fn assign_roles(&mut self) -> Result<(), Complaint> {
        let data = self.nodes.iter().filter_map(|node| match node {
            Node::Input(port) => Some(*port),
            _ => None,
        });
        for port in data.collect::<Vec<_>>() {
            self.note(port, Role::Data);
        }
        for (port, roles) in &self.roles {
            let input = &mut self.inputs[port.0];
            if roles.iter().any(|role| *role != roles[0]) {
                return Err(Complaint::SeveralRoles {
                    port: input.name.clone(),
                });
            }
            input.role = roles[0];
        }
        Ok(())
    }
}
