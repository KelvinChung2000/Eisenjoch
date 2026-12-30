use std::collections::HashMap;
use std::ffi::{c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::OnceLock;

use libloading::Library;

use crate::context::VerilogSources;
use crate::netlist::{
    extended, AsyncLoad, Bits, Cell, Clock, Comparison, Connective, Control, Definition,
    DivisionOperator, Driver, FlipFlop, Instance, Memory, MemoryId, NamedSignal, Net, Netlist,
    NetlistModule, Node, Parameter, ParameterValue, Port, Position, Reduction, ShiftOperator,
    Signal, Trit, WordOperator, WritePort,
};
use crate::residue::{Residue, ResidueCause, Residues};
use crate::Error;

/// The environment variable that names the library built from `native/`.
pub const BRIDGE_VARIABLE: &str = "EISENJOCH_SV_ELAB";

const ENTRY_POINT: &str = "eisenjoch_sv_elab_elaborate_v2";
const FIRST_SIGNAL: u32 = 3;

#[derive(Clone, Copy)]
#[repr(C)]
struct NativeText {
    data: *const u8,
    size: usize,
}

impl NativeText {
    fn new(bytes: &[u8]) -> Self {
        Self {
            data: bytes.as_ptr(),
            size: bytes.len(),
        }
    }

    unsafe fn read(self) -> String {
        if self.size == 0 {
            return String::new();
        }
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(self.data, self.size) })
            .into_owned()
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct NativeNets {
    data: *const u32,
    size: usize,
}

impl NativeNets {
    unsafe fn read(self) -> Bits {
        if self.size == 0 {
            return Vec::new();
        }
        unsafe { std::slice::from_raw_parts(self.data, self.size) }
            .iter()
            .copied()
            .map(net)
            .collect()
    }

    unsafe fn signals(self) -> Vec<Signal> {
        unsafe { self.read() }.into_iter().map(signal).collect()
    }

    unsafe fn trits(self) -> Vec<Trit> {
        let trit = |net| match net {
            Net::Constant(trit) => trit,
            Net::Signal(_) => unreachable!("the bridge passes constants here"),
        };
        unsafe { self.read() }.into_iter().map(trit).collect()
    }
}

fn net(id: u32) -> Net {
    match id {
        0 => Net::LOW,
        1 => Net::HIGH,
        2 => Net::UNDEFINED,
        _ => Net::Signal(Signal(id - FIRST_SIGNAL)),
    }
}

fn signal(net: Net) -> Signal {
    match net {
        Net::Signal(signal) => signal,
        Net::Constant(_) => unreachable!("sv-elab drives signals only"),
    }
}

#[repr(C)]
struct NativeLocation {
    file: NativeText,
    line: u32,
    column: u32,
}

#[derive(Clone, Copy)]
#[repr(C)]
struct NativeControl {
    net: u32,
    active_high: bool,
}

impl NativeControl {
    fn read(self) -> Control {
        Control {
            net: net(self.net),
            active_high: self.active_high,
        }
    }
}

#[derive(Clone, Copy)]
#[repr(C)]
struct NativeClock {
    net: u32,
    rising: bool,
}

impl NativeClock {
    fn read(self) -> Clock {
        Clock {
            net: net(self.net),
            rising: self.rising,
        }
    }
}

#[repr(C)]
struct NativeAsyncLoad {
    control: NativeControl,
    value: NativeNets,
}

#[repr(C)]
struct NativeFlipFlop {
    name: NativeText,
    clock: NativeClock,
    enable: *const NativeControl,
    load: *const NativeAsyncLoad,
    set_and_reset: bool,
    next: NativeNets,
    output: NativeNets,
}

#[repr(C)]
struct NativeWritePort {
    clock: *const NativeClock,
    enable: NativeNets,
    address: NativeNets,
    data: NativeNets,
}

#[repr(C)]
struct NativeConnection {
    name: NativeText,
    direction: u32,
    nets: NativeNets,
}

#[repr(C)]
struct NativeParameter {
    name: NativeText,
    value: NativeNets,
    is_string: bool,
}

#[repr(C)]
struct NativeInstance {
    module: NativeText,
    name: NativeText,
    black_box: bool,
    connections: *const NativeConnection,
    connection_count: usize,
    parameters: *const NativeParameter,
    parameter_count: usize,
    attributes: *const NativeParameter,
    attribute_count: usize,
}

type User = *mut c_void;

#[repr(C)]
struct NativeSink {
    user: User,
    diagnostic: extern "C" fn(User, NativeText),
    module: extern "C" fn(User, NativeText),
    locate: extern "C" fn(User, *const NativeLocation),
    signal: extern "C" fn(User, NativeText, NativeNets),
    input: extern "C" fn(User, NativeText, NativeNets),
    output: extern "C" fn(User, NativeText, NativeNets),
    connect: extern "C" fn(User, NativeNets, NativeNets),
    initialise: extern "C" fn(User, NativeNets, NativeNets),
    unary: extern "C" fn(User, u32, NativeNets, bool, NativeNets),
    binary: extern "C" fn(User, u32, NativeNets, NativeNets, bool, bool, NativeNets),
    mux: extern "C" fn(User, NativeNets, NativeNets, NativeNets, NativeNets),
    demux: extern "C" fn(User, NativeNets, NativeNets, NativeNets),
    shift_down: extern "C" fn(User, NativeNets, NativeNets, bool, NativeNets),
    flip_flop: extern "C" fn(User, *const NativeFlipFlop),
    memory: extern "C" fn(User, u32, NativeText, u32, i32, i32),
    memory_read: extern "C" fn(User, u32, NativeNets, NativeNets),
    memory_write: extern "C" fn(User, u32, *const NativeWritePort),
    memory_init: extern "C" fn(User, u32, u64, bool, NativeNets),
    instance: extern "C" fn(User, *const NativeInstance),
    finish: extern "C" fn(User, u32),
}

#[repr(C)]
struct NativeRequest {
    files: *const NativeText,
    file_count: usize,
    top: NativeText,
}

type Elaborate = unsafe extern "C" fn(*const NativeRequest, *const NativeSink) -> c_int;

#[derive(Clone, Copy)]
enum UnaryOperator {
    Plus,
    Negate,
    Not,
    Reduce { operator: Reduction, inverted: bool },
}

impl UnaryOperator {
    const fn reduce(operator: Reduction, inverted: bool) -> Self {
        Self::Reduce { operator, inverted }
    }

    const BY_CODE: [Self; 10] = [
        Self::Plus,
        Self::Negate,
        Self::Not,
        Self::reduce(Reduction::And, false),
        Self::reduce(Reduction::Or, false),
        Self::reduce(Reduction::Xor, false),
        Self::reduce(Reduction::And, true),
        Self::reduce(Reduction::Or, true),
        Self::reduce(Reduction::Xor, true),
        Self::reduce(Reduction::Or, true),
    ];
}

#[derive(Clone, Copy)]
enum BinaryOperator {
    Word(WordOperator),
    Division(DivisionOperator),
    Power,
    CompareEqual(Comparison),
    CompareOrder(fn(bool) -> Comparison),
    Connect(Connective),
    Shift(ShiftOperator),
}

impl BinaryOperator {
    const BY_CODE: [Self; 25] = [
        Self::Word(WordOperator::Add),
        Self::Word(WordOperator::Subtract),
        Self::Word(WordOperator::Multiply),
        Self::Division(DivisionOperator::Divide),
        Self::Division(DivisionOperator::Remainder),
        Self::Power,
        Self::Word(WordOperator::And),
        Self::Word(WordOperator::Or),
        Self::Word(WordOperator::Xor),
        Self::Word(WordOperator::Xnor),
        Self::CompareEqual(Comparison::Equal),
        Self::CompareEqual(Comparison::NotEqual),
        Self::CompareEqual(Comparison::Equal),
        Self::CompareEqual(Comparison::NotEqual),
        Self::CompareOrder(|signed| Comparison::Less { signed }),
        Self::CompareOrder(|signed| Comparison::LessEqual { signed }),
        Self::CompareOrder(|signed| Comparison::Greater { signed }),
        Self::CompareOrder(|signed| Comparison::GreaterEqual { signed }),
        Self::Connect(Connective::And),
        Self::Connect(Connective::Or),
        Self::Connect(Connective::Implies),
        Self::Connect(Connective::Equivalent),
        Self::Shift(ShiftOperator::Left),
        Self::Shift(ShiftOperator::Right),
        Self::Shift(ShiftOperator::ArithmeticRight),
    ];
}

#[derive(Default)]
struct Recorder {
    netlist: Netlist,
    files: HashMap<String, usize>,
    position: Option<Position>,
    residues: Vec<Residue>,
    diagnostics: String,
}

impl Recorder {
    fn module(&mut self) -> &mut NetlistModule {
        self.netlist
            .modules
            .last_mut()
            .expect("sv-elab names the module first")
    }

    fn reject_at(&mut self, cause: ResidueCause, position: Option<Position>) {
        let location = position.map(|position| self.netlist.location(position));
        let module = Some(self.module().name.clone());
        self.residues.push(Residue {
            module,
            cause,
            location,
        });
    }

    fn reject(&mut self, cause: ResidueCause) {
        self.reject_at(cause, self.position);
    }

    fn drive(&mut self, signal: Signal, driver: Driver) {
        let index = signal.0 as usize;
        let module = self.module();
        if module.drivers.len() <= index {
            module.drivers.resize(index + 1, Driver::Undriven);
        }
        match module.drivers[index] {
            Driver::Undriven => module.drivers[index] = driver,
            _ => {
                module.driven_again.insert(signal);
            }
        }
    }

    fn finish(&mut self, signal_count: usize) {
        let module = self.module();
        module.drivers.resize(signal_count, Driver::Undriven);
        let contested: Vec<_> = module
            .contested()
            .into_iter()
            .map(|declared| (declared.name.clone(), declared.position))
            .collect();
        for (signal, position) in contested {
            self.reject_at(ResidueCause::MultipleDrivers { signal }, position);
        }
    }

    fn connect(&mut self, targets: Vec<Signal>, sources: Bits) {
        assert_eq!(targets.len(), sources.len());
        for (target, source) in targets.into_iter().zip(sources) {
            self.drive(target, Driver::Net(source));
        }
    }

    fn add(&mut self, cell: Cell, outputs: Vec<Signal>) {
        if outputs.is_empty() {
            return;
        }
        let position = self.position;
        let node = self.module().nodes.len();
        for (bit, output) in outputs.iter().enumerate() {
            self.drive(*output, Driver::Node { node, bit });
        }
        self.module().nodes.push(Node {
            cell,
            outputs,
            position,
        });
    }

    fn add_flag(&mut self, cell: Cell, mut outputs: Vec<Signal>) {
        if outputs.len() > 1 {
            let padding = outputs.split_off(1);
            let low = vec![Net::LOW; padding.len()];
            self.connect(padding, low);
        }
        self.add(cell, outputs);
    }

    fn unary(&mut self, operator: UnaryOperator, a: Bits, signed: bool, y: Vec<Signal>) {
        let word = extended(&a, y.len(), signed);
        match operator {
            UnaryOperator::Plus => self.connect(y, word),
            UnaryOperator::Negate => self.add(Cell::Negate { a: word }, y),
            UnaryOperator::Not => self.add(Cell::Not { a: word }, y),
            UnaryOperator::Reduce { operator, inverted } => self.add_flag(
                Cell::Reduce {
                    operator,
                    inverted,
                    a,
                },
                y,
            ),
        }
    }

    fn binary(
        &mut self,
        operator: BinaryOperator,
        [a, b]: [Bits; 2],
        [a_signed, b_signed]: [bool; 2],
        y: Vec<Signal>,
    ) {
        let signed = a_signed && b_signed;
        let widened = |width: usize| [&a, &b].map(|bits| extended(bits, width, signed));
        let common = a.len().max(b.len());
        match operator {
            BinaryOperator::Word(operator) => {
                let [a, b] = widened(y.len());
                self.add(Cell::Word { operator, a, b }, y);
            }
            BinaryOperator::Division(operator) => {
                let [a, b] = widened(common.max(y.len()));
                self.add(
                    Cell::Division {
                        operator,
                        signed,
                        a,
                        b,
                    },
                    y,
                );
            }
            BinaryOperator::Power => self.reject(ResidueCause::Power),
            BinaryOperator::CompareEqual(operator) => {
                let [a, b] = widened(common);
                let pairs = || a.iter().zip(&b);
                if pairs().any(|(a, b)| (*a == Net::UNDEFINED) != (*b == Net::UNDEFINED)) {
                    let mut differs = vec![Net::LOW; y.len()];
                    if let (Comparison::NotEqual, Some(flag)) = (operator, differs.first_mut()) {
                        *flag = Net::HIGH;
                    }
                    self.connect(y, differs);
                    return;
                }
                self.add_flag(Cell::Compare { operator, a, b }, y);
            }
            BinaryOperator::CompareOrder(operator) => {
                let [a, b] = widened(common);
                let operator = operator(signed);
                self.add_flag(Cell::Compare { operator, a, b }, y);
            }
            BinaryOperator::Connect(operator) => {
                self.add_flag(Cell::Connect { operator, a, b }, y);
            }
            BinaryOperator::Shift(operator) => {
                let operator = match operator {
                    ShiftOperator::ArithmeticRight if !a_signed => ShiftOperator::Right,
                    other => other,
                };
                let a = extended(&a, a.len().max(y.len()), a_signed);
                self.add(
                    Cell::Shift {
                        operator,
                        a,
                        amount: b,
                    },
                    y,
                );
            }
        }
    }

    fn port(&mut self, name: String, bits: Bits) {
        let is_input = |port: &Port| port.name == name;
        if self.module().inputs.iter().any(is_input) {
            let declared = |named: &&NamedSignal| named.name == name;
            let position = self.module().signals.iter().find(declared);
            let position = position.and_then(|named| named.position);
            self.reject_at(ResidueCause::PortType { port: name }, position);
            return;
        }
        self.module().outputs.push(Port { name, bits });
    }
}

unsafe fn recorder<'r>(user: User) -> &'r mut Recorder {
    unsafe { &mut *user.cast::<Recorder>() }
}

extern "C" fn diagnostic(user: User, text: NativeText) {
    unsafe {
        recorder(user).diagnostics.push_str(&text.read());
    }
}

extern "C" fn module(user: User, name: NativeText) {
    let name = unsafe { name.read() };
    unsafe { recorder(user) }
        .netlist
        .modules
        .push(NetlistModule {
            name,
            ..NetlistModule::default()
        });
}

extern "C" fn locate(user: User, location: *const NativeLocation) {
    let recorder = unsafe { recorder(user) };
    recorder.position = unsafe { location.as_ref() }.map(|location| {
        let name = unsafe { location.file.read() };
        let files = &mut recorder.netlist.files;
        let file = *recorder.files.entry(name).or_insert_with_key(|name| {
            files.push(PathBuf::from(name));
            files.len() - 1
        });
        Position {
            file,
            line: location.line,
            column: location.column,
        }
    });
}

extern "C" fn named_signal(user: User, name: NativeText, bits: NativeNets) {
    let recorder = unsafe { recorder(user) };
    let position = recorder.position;
    let (name, bits) = unsafe { (name.read(), bits.signals()) };
    recorder.module().signals.push(NamedSignal {
        name,
        bits,
        position,
    });
}

extern "C" fn input(user: User, name: NativeText, nets: NativeNets) {
    let recorder = unsafe { recorder(user) };
    let (name, bits) = unsafe { (name.read(), nets.read()) };
    let port = recorder.module().inputs.len();
    for (bit, net) in bits.iter().enumerate() {
        recorder.drive(signal(*net), Driver::Input { port, bit });
    }
    recorder.module().inputs.push(Port { name, bits });
}

extern "C" fn output(user: User, name: NativeText, nets: NativeNets) {
    let (name, bits) = unsafe { (name.read(), nets.read()) };
    unsafe { recorder(user) }.port(name, bits);
}

extern "C" fn connect(user: User, target: NativeNets, source: NativeNets) {
    let (target, source) = unsafe { (target.signals(), source.read()) };
    unsafe { recorder(user) }.connect(target, source);
}

extern "C" fn initialise(user: User, nets: NativeNets, value: NativeNets) {
    let (signals, value) = unsafe { (nets.signals(), value.trits()) };
    let defined = signals
        .into_iter()
        .zip(value)
        .filter_map(|(signal, trit)| match trit {
            Trit::Low => Some((signal, false)),
            Trit::High => Some((signal, true)),
            Trit::Undefined => None,
        });
    unsafe { recorder(user) }.module().power_on.extend(defined);
}

extern "C" fn unary(user: User, operator: u32, a: NativeNets, signed: bool, y: NativeNets) {
    let operator = UnaryOperator::BY_CODE[operator as usize];
    let (a, y) = unsafe { (a.read(), y.signals()) };
    unsafe { recorder(user) }.unary(operator, a, signed, y);
}

extern "C" fn binary(
    user: User,
    operator: u32,
    a: NativeNets,
    b: NativeNets,
    a_signed: bool,
    b_signed: bool,
    y: NativeNets,
) {
    let operator = BinaryOperator::BY_CODE[operator as usize];
    let (operands, y) = unsafe { ([a.read(), b.read()], y.signals()) };
    unsafe { recorder(user) }.binary(operator, operands, [a_signed, b_signed], y);
}

extern "C" fn mux(
    user: User,
    low: NativeNets,
    high: NativeNets,
    select: NativeNets,
    y: NativeNets,
) {
    let (low, high) = unsafe { (low.read(), high.read()) };
    let (select, y) = unsafe { (select.read(), y.signals()) };
    unsafe { recorder(user) }.add(Cell::Mux { select, low, high }, y);
}

extern "C" fn demux(user: User, word: NativeNets, select: NativeNets, y: NativeNets) {
    let (word, select, y) = unsafe { (word.read(), select.read(), y.signals()) };
    unsafe { recorder(user) }.add(Cell::Demux { word, select }, y);
}

extern "C" fn shift_down(
    user: User,
    a: NativeNets,
    amount: NativeNets,
    amount_signed: bool,
    y: NativeNets,
) {
    let (a, amount, y) = unsafe { (a.read(), amount.read(), y.signals()) };
    let cell = Cell::ShiftDown {
        a,
        amount,
        amount_signed,
    };
    unsafe { recorder(user) }.add(cell, y);
}

extern "C" fn flip_flop(user: User, native: *const NativeFlipFlop) {
    let recorder = unsafe { recorder(user) };
    let native = unsafe { &*native };
    let name = unsafe { native.name.read() };
    let name = name.trim_start_matches("$driver$").to_owned();
    if native.set_and_reset {
        recorder.reject(ResidueCause::SetAndReset { register: name });
        return;
    }
    let load = unsafe { native.load.as_ref() }.map(|load| AsyncLoad {
        control: load.control.read(),
        value: unsafe { load.value.read() },
    });
    let cell = Cell::FlipFlop(FlipFlop {
        name,
        clock: native.clock.read(),
        enable: unsafe { native.enable.as_ref() }.map(|enable| enable.read()),
        load,
        next: unsafe { native.next.read() },
    });
    recorder.add(cell, unsafe { native.output.signals() });
}

extern "C" fn memory(user: User, _: u32, name: NativeText, width: u32, left: i32, right: i32) {
    let recorder = unsafe { recorder(user) };
    let memory = Memory {
        name: unsafe { name.read() },
        width: width as usize,
        lowest_index: left.min(right),
        depth: u64::from(left.abs_diff(right)) + 1,
        contents: HashMap::new(),
        position: recorder.position,
    };
    recorder.module().memories.push(memory);
}

extern "C" fn memory_read(user: User, memory: u32, address: NativeNets, data: NativeNets) {
    let (address, data) = unsafe { (address.read(), data.signals()) };
    let memory = MemoryId(memory as usize);
    unsafe { recorder(user) }.add(Cell::MemoryRead { memory, address }, data);
}

extern "C" fn memory_write(user: User, memory: u32, native: *const NativeWritePort) {
    let recorder = unsafe { recorder(user) };
    let native = unsafe { &*native };
    let memory = MemoryId(memory as usize);
    let Some(clock) = (unsafe { native.clock.as_ref() }) else {
        let name = recorder.module().memories[memory.0].name.clone();
        recorder.reject(ResidueCause::UnclockedMemory { memory: name });
        return;
    };
    let port = WritePort {
        memory,
        clock: clock.read(),
        enable: unsafe { native.enable.read() },
        address: unsafe { native.address.read() },
        data: unsafe { native.data.read() },
    };
    let position = recorder.position;
    recorder.module().writes.push((port, position));
}

extern "C" fn memory_init(user: User, memory: u32, offset: u64, ascending: bool, data: NativeNets) {
    let data = unsafe { data.trits() };
    let memory = &mut unsafe { recorder(user) }.module().memories[memory as usize];
    for (bit, trit) in (offset..).zip(data) {
        let word = bit / memory.width as u64;
        let index = match ascending {
            true => memory.depth - 1 - word,
            false => word,
        };
        let width = memory.width;
        let contents = memory.contents.entry(index);
        contents.or_insert_with(|| vec![Trit::Undefined; width])[bit as usize % width] = trit;
    }
}

extern "C" fn instance(user: User, native: *const NativeInstance) {
    let recorder = unsafe { recorder(user) };
    let native = unsafe { &*native };
    let connections = unsafe { items(native.connections, native.connection_count) };
    let parameters = unsafe { items(native.parameters, native.parameter_count) };
    let attributes = unsafe { items(native.attributes, native.attribute_count) };
    let mut instance = Instance {
        definition: match native.black_box {
            true => Definition::BlackBox,
            false => Definition::Module,
        },
        module: unsafe { native.module.read() },
        name: unsafe { native.name.read() },
        parameters: parameters.iter().map(parameter).collect(),
        attributes: attributes.iter().map(parameter).collect(),
        inputs: Vec::new(),
        outputs: Vec::new(),
    };
    let index = recorder.module().instances.len();
    for connection in connections {
        let (name, bits) = unsafe { (connection.name.read(), connection.nets.read()) };
        match connection.direction {
            0 => instance.inputs.push((name, bits)),
            1 => {
                let port = instance.outputs.len();
                for (bit, net) in bits.iter().enumerate() {
                    let driver = Driver::Instance {
                        instance: index,
                        port,
                        bit,
                    };
                    recorder.drive(signal(*net), driver);
                }
                instance.outputs.push((name, bits));
            }
            _ => recorder.reject(ResidueCause::PortType { port: name }),
        }
    }
    let position = recorder.position;
    recorder.module().instances.push((instance, position));
}

extern "C" fn finish(user: User, signal_count: u32) {
    unsafe { recorder(user) }.finish(signal_count as usize);
}

unsafe fn items<'a, T>(data: *const T, count: usize) -> &'a [T] {
    if count == 0 {
        return &[];
    }
    unsafe { std::slice::from_raw_parts(data, count) }
}

/// A string has no NUL character. Verilog gives the empty string the eight bits of one.
fn parameter(native: &NativeParameter) -> Parameter {
    let bits: Vec<bool> = unsafe { native.value.trits() }
        .into_iter()
        .map(|trit| trit == Trit::High)
        .collect();
    let byte = |bits: &[bool]| {
        bits.iter()
            .rev()
            .fold(0u8, |byte, bit| byte << 1 | u8::from(*bit))
    };
    let value = match native.is_string {
        true => {
            let bytes = bits.chunks(8).rev().map(byte);
            let bytes: Vec<u8> = bytes.filter(|&byte| byte != 0).collect();
            ParameterValue::Text(String::from_utf8_lossy(&bytes).into_owned())
        }
        false => ParameterValue::Integer(bits),
    };
    Parameter {
        name: unsafe { native.name.read() },
        value,
    }
}

struct Bridge {
    elaborate: Elaborate,
    _library: Library,
}

impl Bridge {
    fn open() -> Result<Self, Error> {
        #[expect(
            clippy::disallowed_methods,
            reason = "this is the one reader of the path, and an unset variable is an `Error`"
        )]
        let path = PathBuf::from(std::env::var_os(BRIDGE_VARIABLE).ok_or(Error::BridgeUnset)?);
        let failure = |source| Error::Bridge {
            path: path.clone(),
            source,
        };
        let library = unsafe { Library::new(&path) }.map_err(failure)?;
        let elaborate =
            *unsafe { library.get::<Elaborate>(ENTRY_POINT.as_bytes()) }.map_err(failure)?;
        Ok(Self {
            elaborate,
            _library: library,
        })
    }

    fn get() -> Result<&'static Self, Error> {
        static BRIDGE: OnceLock<Bridge> = OnceLock::new();
        if let Some(bridge) = BRIDGE.get() {
            return Ok(bridge);
        }
        let bridge = Self::open()?;
        Ok(BRIDGE.get_or_init(|| bridge))
    }
}

/// Elaborates `sources` with sv-elab, which flattens the hierarchy except at
/// `keep_hierarchy` modules and black boxes.
pub(crate) fn elaborate(sources: &VerilogSources) -> Result<Netlist, Error> {
    let bridge = Bridge::get()?;
    let files: Vec<_> = sources
        .files
        .iter()
        .map(|file| NativeText::new(file.as_os_str().as_bytes()))
        .collect();
    let request = NativeRequest {
        files: files.as_ptr(),
        file_count: files.len(),
        top: NativeText::new(sources.top.as_bytes()),
    };
    let mut recorder = Recorder::default();
    let sink = NativeSink {
        user: (&raw mut recorder).cast(),
        diagnostic,
        module,
        locate,
        signal: named_signal,
        input,
        output,
        connect,
        initialise,
        unary,
        binary,
        mux,
        demux,
        shift_down,
        flip_flop,
        memory,
        memory_read,
        memory_write,
        memory_init,
        instance,
        finish,
    };
    if unsafe { (bridge.elaborate)(&raw const request, &raw const sink) } != 0 {
        return Err(Error::Import(recorder.diagnostics.trim().to_owned()));
    }
    match Residues::new(recorder.residues) {
        Some(residues) => Err(Error::Residue(residues)),
        None => Ok(recorder.netlist),
    }
}
