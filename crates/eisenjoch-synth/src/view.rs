use std::collections::{HashMap, HashSet};
use std::ffi::{c_uint, CString};

use num_bigint::BigUint;

pub use crate::contents::Contents;
use crate::context::OwnedModule;
use crate::ffi::{collect_text, Api, HWModulePort, MlirAttribute, MlirType};
use crate::operation::{Location, Operation, Value};
use crate::pass::Unit;
use crate::target::Resources;

/// A type whose values a design carries. Aggregate members are in CIRCT order,
/// so the first struct field holds the most significant bits.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Type {
    Integer { width: u32 },
    Clock,
    Array { length: u64, element: Box<Self> },
    Struct(Vec<Self>),
    Union(Vec<UnionField>),
    Memory { depth: u64, width: u32 },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct UnionField {
    pub ty: Type,
    pub offset: u64,
}

impl Type {
    /// The number of bits that a value of the type holds. A memory holds all its words.
    pub fn width(&self) -> u64 {
        match self {
            Self::Integer { width } => (*width).into(),
            Self::Clock => 1,
            Self::Array { length, element } => length * element.width(),
            Self::Struct(fields) => fields.iter().map(Self::width).sum(),
            Self::Union(fields) => fields
                .iter()
                .map(|field| field.offset + field.ty.width())
                .max()
                .unwrap_or(0),
            Self::Memory { depth, width } => depth * u64::from(*width),
        }
    }

    fn read(api: &Api, raw: MlirType) -> Option<Self> {
        unsafe {
            if (api.mlirTypeIsAInteger)(raw) {
                let width = (api.mlirIntegerTypeGetWidth)(raw);
                return Some(Self::Integer { width });
            }
            if (api.seqTypeIsAClock)(raw) {
                return Some(Self::Clock);
            }
            if (api.hwTypeIsAArrayType)(raw) {
                let element = Self::read(api, (api.hwArrayTypeGetElementType)(raw))?;
                return Some(Self::Array {
                    length: (api.hwArrayTypeGetSize)(raw) as u64,
                    element: Box::new(element),
                });
            }
            if (api.hwTypeIsAStructType)(raw) {
                return (0..(api.hwStructTypeGetNumFields)(raw) as c_uint)
                    .map(|index| Self::read(api, (api.hwStructTypeGetFieldNum)(raw, index).ty))
                    .collect::<Option<_>>()
                    .map(Self::Struct);
            }
            if (api.hwTypeIsAUnionType)(raw) {
                return (0..(api.hwUnionTypeGetNumFields)(raw) as c_uint)
                    .map(|index| {
                        let field = (api.hwUnionTypeGetFieldNum)(raw, index);
                        Some(UnionField {
                            ty: Self::read(api, field.ty)?,
                            offset: field.offset as u64,
                        })
                    })
                    .collect::<Option<_>>()
                    .map(Self::Union);
            }
            if (api.seqTypeIsAFirMem)(raw) {
                return Some(Self::Memory {
                    depth: (api.seqFirMemTypeGetDepth)(raw),
                    width: (api.seqFirMemTypeGetWidth)(raw),
                });
            }
        }
        None
    }

    pub(crate) fn of(api: &Api, value: Value<'_>) -> Option<Self> {
        Self::read(api, unsafe { (api.mlirValueGetType)(value.0) })
    }
}

/// An integer of `width` bits, in 64-bit words with the least significant first.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Constant {
    pub width: u32,
    pub words: Vec<u64>,
}

impl Constant {
    /// `value` in `width` bits, which hold it.
    pub(crate) fn new(width: u32, value: &BigUint) -> Self {
        assert!(value.bits() <= width.into());
        let mut words = value.to_u64_digits();
        words.resize(width.div_ceil(64).max(1) as usize, 0);
        Self { width, words }
    }

    pub(crate) fn value(&self) -> BigUint {
        let bytes: Vec<_> = self
            .words
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        BigUint::from_bytes_le(&bytes)
    }

    pub(crate) fn read(api: &Api, attribute: MlirAttribute) -> Self {
        unsafe {
            assert!((api.mlirAttributeIsAInteger)(attribute));
            let mut words = vec![0; (api.mlirIntegerAttrGetValueNumWords)(attribute) as usize];
            (api.mlirIntegerAttrGetValueWords)(attribute, words.as_mut_ptr());
            Self {
                width: (api.mlirIntegerAttrGetValueBitWidth)(attribute),
                words,
            }
        }
    }
}

/// The value of an array or a struct. The first element of an array has the highest index.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Aggregate {
    Integer(Constant),
    Elements(Vec<Self>),
}

impl Aggregate {
    /// The width and the bits of the value.
    pub(crate) fn flatten(&self) -> (u32, BigUint) {
        match self {
            Self::Integer(constant) => (constant.width, constant.value()),
            Self::Elements(elements) => {
                let elements = elements.iter().map(Self::flatten);
                elements.fold(
                    (0, BigUint::ZERO),
                    |(width, bits), (low_width, low_bits)| {
                        (width + low_width, (bits << low_width) | low_bits)
                    },
                )
            }
        }
    }

    fn read(api: &Api, attribute: MlirAttribute) -> Option<Self> {
        unsafe {
            if (api.mlirAttributeIsAInteger)(attribute) {
                return Some(Self::Integer(Constant::read(api, attribute)));
            }
            if (api.mlirAttributeIsAArray)(attribute) {
                return (0..(api.mlirArrayAttrGetNumElements)(attribute))
                    .map(|index| Self::read(api, (api.mlirArrayAttrGetElement)(attribute, index)))
                    .collect::<Option<_>>()
                    .map(Self::Elements);
            }
        }
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Predicate {
    Eq,
    Ne,
    Slt,
    Sle,
    Sgt,
    Sge,
    Ult,
    Ule,
    Ugt,
    Uge,
    CaseEq,
    CaseNe,
    WildcardEq,
    WildcardNe,
}

impl Predicate {
    const BY_CODE: [Self; 14] = [
        Self::Eq,
        Self::Ne,
        Self::Slt,
        Self::Sle,
        Self::Sgt,
        Self::Sge,
        Self::Ult,
        Self::Ule,
        Self::Ugt,
        Self::Uge,
        Self::CaseEq,
        Self::CaseNe,
        Self::WildcardEq,
        Self::WildcardNe,
    ];

    pub(crate) fn code(self) -> i64 {
        code(&Self::BY_CODE, &self)
    }
}

pub(crate) fn code<T: PartialEq>(by_code: &[T], value: &T) -> i64 {
    by_code
        .iter()
        .position(|candidate| candidate == value)
        .expect("every variant has a CIRCT code") as i64
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ClockLevel {
    Low,
    High,
}

impl ClockLevel {
    fn read(api: &Api, attribute: MlirAttribute) -> Option<Self> {
        let text = collect_text(|append, sink| unsafe {
            (api.mlirAttributePrint)(attribute, append, sink);
        });
        match text.as_str() {
            "#seq<clock_constant low> : !seq.clock" => Some(Self::Low),
            "#seq<clock_constant high> : !seq.clock" => Some(Self::High),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReadUnderWrite {
    Undefined,
    Old,
    New,
}

impl ReadUnderWrite {
    pub(crate) const BY_CODE: [Self; 3] = [Self::Undefined, Self::Old, Self::New];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WriteUnderWrite {
    Undefined,
    PortOrder,
}

impl WriteUnderWrite {
    pub(crate) const BY_CODE: [Self; 2] = [Self::Undefined, Self::PortOrder];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ResetKind {
    Synchronous,
    Asynchronous,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Reset<'m> {
    pub kind: ResetKind,
    pub signal: Value<'m>,
    pub value: Value<'m>,
}

/// A rising-edge register. `preset` is its power-on value.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Register<'m> {
    pub name: Option<&'m str>,
    pub next: Value<'m>,
    pub clock: Value<'m>,
    pub enable: Option<Value<'m>>,
    pub reset: Option<Reset<'m>>,
    pub preset: Option<Constant>,
}

/// A latch, which takes `data` while `enable` is high. Each width has its own module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Latch<'m> {
    pub(crate) enable: Value<'m>,
    pub(crate) data: Value<'m>,
}

impl<'m> Latch<'m> {
    pub(crate) fn read(operation: Operation<'m>) -> Option<Self> {
        match OpKind::read(operation)? {
            OpKind::Instance { module, .. } if module.starts_with(HwModule::LATCH) => {
                let &[enable, data] = operation.operands().as_slice() else {
                    unreachable!("a latch has an enable and data")
                };
                Some(Self { enable, data })
            }
            _ => None,
        }
    }
}

/// A memory array. Its ports are the ops that take its result as `memory`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Memory<'m> {
    pub name: Option<&'m str>,
    pub depth: u64,
    pub width: u32,
    pub mask_width: Option<u32>,
    pub read_latency: u32,
    pub write_latency: u32,
    pub read_under_write: ReadUnderWrite,
    pub write_under_write: WriteUnderWrite,
    pub contents: Option<Contents<'m>>,
}

impl<'m> Memory<'m> {
    /// Names the attribute with the file that holds the initial contents.
    pub(crate) const FILE: &'static str = "init";

    /// The name for messages and cells, also of a memory without a name.
    pub(crate) fn label(&self) -> &'m str {
        let name = self.name.filter(|name| !name.is_empty());
        name.unwrap_or("memory")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MemoryRead<'m> {
    pub memory: Value<'m>,
    pub address: Value<'m>,
    pub clock: Value<'m>,
    pub enable: Option<Value<'m>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MemoryWrite<'m> {
    pub memory: Value<'m>,
    pub address: Value<'m>,
    pub clock: Value<'m>,
    pub enable: Option<Value<'m>>,
    pub data: Value<'m>,
    pub mask: Option<Value<'m>>,
}

/// A port that writes `data` when `write` is high and reads otherwise.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MemoryReadWrite<'m> {
    pub memory: Value<'m>,
    pub address: Value<'m>,
    pub clock: Value<'m>,
    pub enable: Option<Value<'m>>,
    pub data: Value<'m>,
    pub write: Value<'m>,
    pub mask: Option<Value<'m>>,
}

/// The synthesisable hw, comb, synth and seq ops. A variant names its operands only
/// where some of them are optional. Others take [`Op::operands`] in CIRCT order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum OpKind<'m> {
    Constant(Constant),
    AggregateConstant(Aggregate),
    Wire {
        name: Option<&'m str>,
    },
    Bitcast,
    Instance {
        name: &'m str,
        module: &'m str,
    },
    Output,
    ArrayCreate,
    ArrayConcat,
    ArraySlice,
    ArrayGet,
    ArrayInject,
    StructCreate,
    StructExtract {
        field: u32,
    },
    StructInject {
        field: u32,
    },
    StructExplode,
    UnionCreate {
        field: u32,
    },
    UnionExtract {
        field: u32,
    },
    Add,
    Sub,
    Mul,
    DivU,
    DivS,
    ModU,
    ModS,
    Shl,
    ShrU,
    ShrS,
    And,
    Or,
    Xor,
    ICmp(Predicate),
    Parity,
    Extract {
        low_bit: u32,
    },
    Concat,
    Replicate,
    Reverse,
    Mux,
    TruthTable(Vec<bool>),
    /// A bitwise AND that first complements the operands whose flag is set.
    AndInverter(Vec<bool>),
    Register(Register<'m>),
    Memory(Memory<'m>),
    MemoryRead(MemoryRead<'m>),
    MemoryWrite(MemoryWrite<'m>),
    MemoryReadWrite(MemoryReadWrite<'m>),
    ClockGate {
        enable: Value<'m>,
        test_enable: Option<Value<'m>>,
    },
    ClockMux,
    ClockInverter,
    ClockDivider {
        log2_ratio: u64,
    },
    ConstantClock(ClockLevel),
    ToClock,
    FromClock,
}

impl<'m> OpKind<'m> {
    pub(crate) fn read(op: Operation<'m>) -> Option<Self> {
        Some(match op.name() {
            "hw.constant" => Self::Constant(Constant::read(op.api, op.required("value"))),
            "hw.aggregate_constant" => {
                Self::AggregateConstant(Aggregate::read(op.api, op.required("fields"))?)
            }
            "hw.wire" => Self::Wire {
                name: op.string("name"),
            },
            "hw.bitcast" => Self::Bitcast,
            "hw.instance" => Self::Instance {
                name: op.string("instanceName")?,
                module: unsafe {
                    (op.api.mlirSymbolRefAttrGetRootReference)(op.required("moduleName")).str()
                },
            },
            "hw.output" => Self::Output,
            "hw.array_create" => Self::ArrayCreate,
            "hw.array_concat" => Self::ArrayConcat,
            "hw.array_slice" => Self::ArraySlice,
            "hw.array_get" => Self::ArrayGet,
            "hw.array_inject" => Self::ArrayInject,
            "hw.struct_create" => Self::StructCreate,
            "hw.struct_extract" => Self::StructExtract {
                field: integer(op, "fieldIndex"),
            },
            "hw.struct_inject" => Self::StructInject {
                field: integer(op, "fieldIndex"),
            },
            "hw.struct_explode" => Self::StructExplode,
            "hw.union_create" => Self::UnionCreate {
                field: integer(op, "fieldIndex"),
            },
            "hw.union_extract" => Self::UnionExtract {
                field: integer(op, "fieldIndex"),
            },
            "comb.add" => Self::Add,
            "comb.sub" => Self::Sub,
            "comb.mul" => Self::Mul,
            "comb.divu" => Self::DivU,
            "comb.divs" => Self::DivS,
            "comb.modu" => Self::ModU,
            "comb.mods" => Self::ModS,
            "comb.shl" => Self::Shl,
            "comb.shru" => Self::ShrU,
            "comb.shrs" => Self::ShrS,
            "comb.and" => Self::And,
            "comb.or" => Self::Or,
            "comb.xor" => Self::Xor,
            "comb.icmp" => Self::ICmp(coded(op, "predicate", &Predicate::BY_CODE)),
            "comb.parity" => Self::Parity,
            "comb.extract" => Self::Extract {
                low_bit: integer(op, "lowBit"),
            },
            "comb.concat" => Self::Concat,
            "comb.replicate" => Self::Replicate,
            "comb.reverse" => Self::Reverse,
            "comb.mux" => Self::Mux,
            "comb.truth_table" => Self::TruthTable(booleans(op, "lookupTable")),
            "synth.aig.and_inv" => Self::AndInverter(booleans(op, "inverted")),
            "seq.firreg" => Self::Register(fir_register(op)),
            "seq.compreg" => {
                let [next, clock, reset, reset_value, initial] = op.operand_segments();
                let enable = Vec::new();
                Self::Register(comp_register(
                    op,
                    [next, clock, enable, reset, reset_value, initial],
                )?)
            }
            "seq.compreg.ce" => Self::Register(comp_register(op, op.operand_segments())?),
            "seq.firmem" => Self::Memory(memory(op)?),
            "seq.firmem.read_port" => Self::MemoryRead(memory_read(op)),
            "seq.firmem.write_port" => Self::MemoryWrite(memory_write(op)),
            "seq.firmem.read_write_port" => Self::MemoryReadWrite(memory_read_write(op)),
            "seq.clock_gate" => {
                let operands = op.operands();
                Self::ClockGate {
                    enable: operands[1],
                    test_enable: operands.get(2).copied(),
                }
            }
            "seq.clock_mux" => Self::ClockMux,
            "seq.clock_inv" => Self::ClockInverter,
            "seq.clock_div" => Self::ClockDivider {
                log2_ratio: unsigned(op, "pow2"),
            },
            "seq.const_clock" => {
                Self::ConstantClock(ClockLevel::read(op.api, op.required("value"))?)
            }
            "seq.to_clock" => Self::ToClock,
            "seq.from_clock" => Self::FromClock,
            _ => return None,
        })
    }
}

fn memory_read(op: Operation<'_>) -> MemoryRead<'_> {
    let operands = op.operands();
    MemoryRead {
        memory: operands[0],
        address: operands[1],
        clock: operands[2],
        enable: operands.get(3).copied(),
    }
}

fn memory_write(op: Operation<'_>) -> MemoryWrite<'_> {
    let [memory, address, clock, enable, data, mask] = op.operand_segments();
    MemoryWrite {
        memory: memory[0],
        address: address[0],
        clock: clock[0],
        enable: enable.first().copied(),
        data: data[0],
        mask: mask.first().copied(),
    }
}

fn memory_read_write(op: Operation<'_>) -> MemoryReadWrite<'_> {
    let [memory, address, clock, enable, data, write, mask] = op.operand_segments();
    MemoryReadWrite {
        memory: memory[0],
        address: address[0],
        clock: clock[0],
        enable: enable.first().copied(),
        data: data[0],
        write: write[0],
        mask: mask.first().copied(),
    }
}

fn unsigned(op: Operation<'_>, name: &str) -> u64 {
    Constant::read(op.api, op.required(name)).words[0]
}

fn integer(op: Operation<'_>, name: &str) -> u32 {
    unsigned(op, name)
        .try_into()
        .expect("verified i32 attributes fit in 32 bits")
}

fn coded<T: Copy>(op: Operation<'_>, name: &str, by_code: &[T]) -> T {
    by_code[unsigned(op, name) as usize]
}

fn booleans(op: Operation<'_>, name: &str) -> Vec<bool> {
    let array = op.required(name);
    (0..unsafe { (op.api.mlirDenseArrayGetNumElements)(array) })
        .map(|index| unsafe { (op.api.mlirDenseBoolArrayGetElement)(array, index) })
        .collect()
}

fn fir_register(op: Operation<'_>) -> Register<'_> {
    let operands = op.operands();
    let kind = match op.attribute("isAsync") {
        Some(_) => ResetKind::Asynchronous,
        None => ResetKind::Synchronous,
    };
    Register {
        name: op.string("name"),
        next: operands[0],
        clock: operands[1],
        enable: None,
        reset: operands.get(2).map(|signal| Reset {
            kind,
            signal: *signal,
            value: operands[3],
        }),
        preset: op
            .attribute("preset")
            .map(|preset| Constant::read(op.api, preset)),
    }
}

fn comp_register<'m>(
    op: Operation<'m>,
    [next, clock, enable, reset, reset_value, initial]: [Vec<Value<'m>>; 6],
) -> Option<Register<'m>> {
    initial.is_empty().then(|| Register {
        name: op.string("name"),
        next: next[0],
        clock: clock[0],
        enable: enable.first().copied(),
        reset: reset.first().map(|signal| Reset {
            kind: ResetKind::Synchronous,
            signal: *signal,
            value: reset_value[0],
        }),
        preset: None,
    })
}

fn memory(op: Operation<'_>) -> Option<Memory<'_>> {
    let api = op.api;
    let ty = unsafe { (api.mlirValueGetType)(op.results()[0].0) };
    let depth = unsafe { (api.seqFirMemTypeGetDepth)(ty) };
    let width = unsafe { (api.seqFirMemTypeGetWidth)(ty) };
    let has_file = op.attribute(Memory::FILE).is_some();
    let contents = Contents::read(op, depth, width);
    if has_file != contents.is_some() {
        return None;
    }
    Some(Memory {
        name: op.string("name"),
        depth,
        width,
        contents,
        mask_width: unsafe { (api.seqFirMemTypeHasMask)(ty) }
            .then(|| unsafe { (api.seqFirMemTypeGetMaskWidth)(ty) }),
        read_latency: integer(op, "readLatency"),
        write_latency: integer(op, "writeLatency"),
        read_under_write: coded(op, "ruw", &ReadUnderWrite::BY_CODE),
        write_under_write: coded(op, "wuw", &WriteUnderWrite::BY_CODE),
    })
}

/// One op of an [`HwModule`]. A location is `None` for an op that a pass made
/// without a source position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Op<'m> {
    pub kind: OpKind<'m>,
    pub operands: Vec<Value<'m>>,
    pub results: Vec<Value<'m>>,
    pub location: Option<Location>,
}

impl<'m> Op<'m> {
    pub(crate) fn read(operation: Operation<'m>) -> Option<Self> {
        let results = operation.results();
        if results
            .iter()
            .any(|result| Type::of(operation.api, *result).is_none())
        {
            return None;
        }
        Some(Self {
            kind: OpKind::read(operation)?,
            operands: operation.operands(),
            results,
            location: operation.location(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    Input,
    Output,
}

/// A module port. `value` is what an input supplies or what drives an output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Port<'m> {
    pub name: &'m str,
    pub direction: Direction,
    pub ty: Type,
    pub value: Value<'m>,
}

impl<'m> Operation<'m> {
    /// The name in Verilog of a hw module or of the declaration of one.
    pub(crate) fn module_name(self) -> &'m str {
        self.string(HwModule::VERILOG_NAME)
            .or_else(|| self.string(HwModule::SYMBOL))
            .expect("verified modules have a name")
    }

    /// The ports of a hw module or of the declaration of one.
    pub(crate) fn port_types(self) -> Vec<(&'m str, Direction, MlirType)> {
        let api = self.api;
        unsafe {
            let ty = (api.mlirTypeAttrGetValue)(self.required("module_type"));
            let count = (api.hwModuleTypeGetNumInputs)(ty) + (api.hwModuleTypeGetNumOutputs)(ty);
            let ports = (0..count).map(|index| {
                let mut port = HWModulePort::EMPTY;
                (api.hwModuleTypeGetPort)(ty, index, &raw mut port);
                let name = (api.mlirStringAttrGetValue)(port.name).str();
                let direction = match port.direction {
                    HWModulePort::INPUT => Direction::Input,
                    HWModulePort::OUTPUT => Direction::Output,
                    other => unreachable!("port `{name}` has CIRCT direction {other}"),
                };
                (name, direction, port.ty)
            });
            ports.collect()
        }
    }
}

#[derive(Clone, Copy)]
pub struct HwModule<'m>(Operation<'m>);

impl<'m> Unit<'m> for HwModule<'m> {
    const OP: &'static str = "hw.module";

    fn new(operation: Operation<'m>) -> Self {
        Self(operation)
    }
}

/// A hw module contains an instance of itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("A module instantiates itself. Remove the recursive instance.")]
pub(crate) struct RecursiveInstance;

/// A design without one module at the top.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{roots} modules have no parent, and the design needs one top module. Keep only what is under one of them.")]
pub struct NoSingleTop {
    pub roots: usize,
}

/// All hw modules, which refer to each other by name.
pub(crate) struct Design<'m>(Operation<'m>);

impl<'m> Unit<'m> for Design<'m> {
    const OP: &'static str = "builtin.module";

    fn new(operation: Operation<'m>) -> Self {
        Self(operation)
    }
}

impl<'m> Design<'m> {
    pub(crate) fn copy(&self) -> OwnedModule {
        OwnedModule::copy_of(self.0)
    }

    pub(crate) fn warn(&self, message: &str) {
        let message = CString::new(message).expect("a message has no NUL byte");
        let Self(operation) = self;
        unsafe { (operation.api.mlirEmitWarning)(operation.raw_location(), message.as_ptr()) };
    }

    pub(crate) fn operation(&self) -> Operation<'m> {
        self.0
    }

    /// Another design in the same MLIR context, which has no other ops than the
    /// importer makes.
    pub(crate) fn parse(&self, text: &str) -> OwnedModule {
        OwnedModule::parse(self.0, text)
    }

    pub(crate) fn modules(&self) -> impl Iterator<Item = HwModule<'m>> {
        HwModule::defined_in(self.0)
    }

    /// The one module without a parent.
    pub(crate) fn top(&self) -> Result<HwModule<'m>, NoSingleTop> {
        let instantiated: HashSet<_> = self.modules().flat_map(HwModule::instances).collect();
        let modules = self.modules();
        let roots = modules.filter(|module| !instantiated.contains(module.name()));
        let roots: Vec<_> = roots.collect();
        match roots.as_slice() {
            [top] => Ok(*top),
            _ => Err(NoSingleTop { roots: roots.len() }),
        }
    }

    /// The modules, parents first, with the number of times that the device holds
    /// each of them. The device holds a module without parents once.
    pub(crate) fn instance_counts(&self) -> Result<Vec<(HwModule<'m>, u64)>, RecursiveInstance> {
        let modules: Vec<_> = self.modules().collect();
        let index: HashMap<_, _> = (0..).zip(&modules).map(|(at, m)| (m.name(), at)).collect();
        let children: Vec<Vec<usize>> = modules
            .iter()
            .map(|module| {
                let defined = module.instances().filter_map(|child| index.get(child));
                defined.copied().collect()
            })
            .collect();
        let mut waiting = vec![0_usize; modules.len()];
        for child in children.iter().flatten() {
            waiting[*child] += 1;
        }
        let mut counts: Vec<u64> = waiting
            .iter()
            .map(|parents| (*parents == 0).into())
            .collect();
        let mut ready: Vec<_> = (0..modules.len()).filter(|at| waiting[*at] == 0).collect();
        let mut ordered = Vec::new();
        while let Some(at) = ready.pop() {
            ordered.push((modules[at], counts[at]));
            for child in &children[at] {
                counts[*child] += counts[at];
                waiting[*child] -= 1;
                if waiting[*child] == 0 {
                    ready.push(*child);
                }
            }
        }
        if ordered.len() < modules.len() {
            return Err(RecursiveInstance);
        }
        Ok(ordered)
    }
}

impl<'m> HwModule<'m> {
    pub(crate) const DECLARATION: &'static str = "hw.module.extern";
    pub(crate) const SYMBOL: &'static str = "sym_name";
    /// Holds the name in Verilog of a declared module, if it is not the symbol.
    pub(crate) const VERILOG_NAME: &'static str = "verilogName";
    /// Names the attribute that holds the Verilog text of a declared module.
    pub(crate) const DEFINITION: &'static str = "eisenjoch.definition";
    /// Names the attribute that holds the attributes of an instance in Verilog.
    pub(crate) const VERILOG_ATTRIBUTES: &'static str = "eisenjoch.verilog_attributes";
    /// Names the attribute with the [`Resources`] that hold memories in one instance.
    const MEMORY_RESOURCES: &'static str = "eisenjoch.memory_resources";
    /// Starts the name of the module that holds a latch. The width follows.
    pub(crate) const LATCH: &'static str = "eisenjoch_latch";

    pub(crate) fn instances(self) -> impl Iterator<Item = &'m str> {
        let operations = self.0.body();
        operations.filter_map(|operation| match OpKind::read(operation) {
            Some(OpKind::Instance { module, .. }) => Some(module),
            _ => None,
        })
    }

    pub(crate) fn defined_in(design: Operation<'m>) -> impl Iterator<Item = Self> {
        design
            .body()
            .filter(|operation| operation.name() == Self::OP)
            .map(Self)
    }

    pub(crate) fn operation(self) -> Operation<'m> {
        self.0
    }

    /// What holds memories and shift registers in one instance.
    pub(crate) fn memory_resources(self) -> Resources {
        let Self(module) = self;
        let Some(_) = module.attribute(Self::MEMORY_RESOURCES) else {
            return Resources::default();
        };
        let amounts = module.elements(Self::MEMORY_RESOURCES);
        Resources::from_amounts(amounts.map(|amount| Constant::read(module.api, amount).words[0]))
    }

    pub(crate) fn set_memory_resources(self, resources: Resources) {
        let Self(module) = self;
        let api = module.api;
        let context = unsafe { (api.mlirOperationGetContext)(module.raw) };
        let amounts = resources.amounts().map(|amount| {
            let amount = i64::try_from(amount).expect("a device has fewer sites and blocks");
            unsafe { (api.mlirIntegerAttrGet)((api.mlirIntegerTypeGet)(context, 64), amount) }
        });
        let amounts: Vec<_> = amounts.collect();
        let amounts =
            unsafe { (api.mlirArrayAttrGet)(context, amounts.len() as isize, amounts.as_ptr()) };
        module.set_attribute(Self::MEMORY_RESOURCES, amounts);
    }

    pub fn name(&self) -> &'m str {
        self.0
            .string(Self::SYMBOL)
            .expect("verified modules have a name")
    }

    /// The ports in declaration order.
    pub fn ports(&self) -> Vec<Port<'m>> {
        self.raw_ports()
            .into_iter()
            .map(|(name, direction, value)| Port {
                name,
                direction,
                ty: self.type_of(value),
                value,
            })
            .collect()
    }

    pub fn ops(&self) -> impl Iterator<Item = Op<'m>> {
        self.0
            .body()
            .map(|operation| Op::read(operation).expect("a checked module has typed ops only"))
    }

    pub fn type_of(&self, value: Value<'m>) -> Type {
        Type::of(self.0.api, value).expect("a checked module has typed values only")
    }

    pub(crate) fn untyped_ports(&self) -> impl Iterator<Item = (&'m str, Option<Location>)> {
        let api = self.0.api;
        self.raw_ports()
            .into_iter()
            .filter(|(_, _, value)| Type::of(api, *value).is_none())
            .map(|(name, _, value)| {
                let location = unsafe { (api.mlirValueGetLocation)(value.0) };
                (name, Location::resolve(api, location))
            })
    }

    fn raw_ports(&self) -> Vec<(&'m str, Direction, Value<'m>)> {
        let api = self.0.api;
        let body = self.0.body_block();
        let mut inputs =
            (0..).map(|index| Value::new(unsafe { (api.mlirBlockGetArgument)(body, index) }));
        let mut outputs = self.0.block_terminator().operands().into_iter();
        self.0
            .port_types()
            .into_iter()
            .map(|(name, direction, _)| {
                let value = match direction {
                    Direction::Input => inputs.next(),
                    Direction::Output => outputs.next(),
                };
                (
                    name,
                    direction,
                    value.expect("verified modules drive every port"),
                )
            })
            .collect()
    }
}
