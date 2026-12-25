mod plan;
mod shared;

use std::collections::HashMap;
use std::sync::Arc;

use plan::{Demand, Plan, ResetDemand};
use shared::Shared;

use super::nets::{single_literal, Nets};
use super::pins::{Clause, Condition, Data, Literal, Muxes, Pins};
use crate::cell::{Cell, Declarations};
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::register_type::{Polarity, RegisterPin, RegisterType, ResetRank};
use crate::rewrite::{rewrite_module, Rewriter};
use crate::technology::Technology;
use crate::view::{Design, HwModule, OpKind, Register, ResetKind};
use crate::wiring::Bit;

/// Makes a flip-flop or a latch of Yosys's internal cell library for every bit of a
/// register or a latch, of a type and with an initial value that the technology has.
/// The muxes that hold a bit or load a constant become its enable and its synchronous
/// reset. Equal bits share a cell. A register without a preset starts with any value.
#[derive(Clone)]
pub(super) struct LegalizeRegisters {
    technology: Arc<Technology>,
}

impl Pass for LegalizeRegisters {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "legalize-registers";
    const SUMMARY: &'static str = "Map registers and latches to the types that the technology has";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let mut declarations = Declarations::of(&design);
        for module in design.modules() {
            rewrite_module(module, |rewriter| {
                let mut legalizer = Legalizer {
                    technology: &self.technology,
                    declarations: &mut declarations,
                    nets: Nets::default(),
                    plans: HashMap::new(),
                };
                legalizer.legalize(module, rewriter)
            })?;
        }
        declarations.remove_unused(|module| module.starts_with(HwModule::LATCH));
        Ok(())
    }
}

struct Legalizer<'t, 'd, 'm> {
    technology: &'t Technology,
    declarations: &'d mut Declarations<'m>,
    nets: Nets<'m>,
    plans: HashMap<Demand, Plan>,
}

/// One bit of a register or a latch, and what its pins do.
struct Storage<'m> {
    name: String,
    held: Bit<'m>,
    pins: StoragePins<'m>,
}

/// Bits with equal pins hold the same value.
#[derive(Clone, PartialEq, Eq, Hash)]
struct StoragePins<'m> {
    /// `None` for a latch.
    clock: Option<Literal<'m>>,
    reset: Option<(bool, Condition<'m>)>,
    is_asynchronous: bool,
    enable: Vec<Clause<'m>>,
    data: Data<'m>,
    /// The value before the first clock edge, if the source gives one.
    start: Option<bool>,
}

/// The bits of one op, the least significant one first.
struct StorageWord<'m> {
    operation: Operation<'m>,
    name: String,
    bits: Vec<Storage<'m>>,
}

impl<'m> Legalizer<'_, '_, 'm> {
    /// Reads all registers before it replaces the first one, because the pins of one
    /// can refer to another.
    fn legalize(
        &mut self,
        module: HwModule<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Result<(), PassFailure> {
        let muxes = Muxes::of(module);
        let operations: Vec<_> = module.operation().body().collect();
        let mut words = Vec::new();
        for operation in operations {
            match OpKind::read(operation) {
                Some(OpKind::Register(register)) => {
                    rewriter.insert_before(operation, operation);
                    words.push(read_register(rewriter, &muxes, operation, &register)?);
                }
                Some(OpKind::Instance { name, module }) if module.starts_with(HwModule::LATCH) => {
                    words.push(read_latch(operation, name));
                }
                _ => {}
            }
        }
        let shared = Shared::among(&mut words);
        let mut outputs: HashMap<Bit<'m>, Value<'m>> = HashMap::new();
        let mut mapped = Vec::new();
        for StorageWord {
            operation,
            name,
            bits,
        } in words
        {
            rewriter.insert_before(operation, operation);
            let mut nets = Vec::with_capacity(bits.len());
            for storage in bits {
                let held = storage.held;
                let net = match shared.source(held) {
                    Bit::Constant(constant) => self.nets.bit(rewriter, Bit::Constant(constant)),
                    source if source != held => outputs[&source],
                    _ => self.cell(rewriter, storage)?,
                };
                outputs.insert(held, net);
                nets.push(net);
            }
            mapped.push((operation, word_of(rewriter, nets, &name)));
        }
        for (operation, word) in mapped {
            unsafe { rewriter.replace(operation, word) };
        }
        Ok(())
    }

    fn plan(&mut self, register: &str, demand: Demand) -> Result<Plan, PassFailure> {
        if let Some(plan) = self.plans.get(&demand) {
            return Ok(*plan);
        }
        let plan = Plan::of(&self.technology.registers, demand);
        let plan = plan.ok_or_else(|| PassFailure::NoRegisterType {
            register: register.to_owned(),
            demand: demand.to_string(),
        })?;
        self.plans.insert(demand, plan);
        Ok(plan)
    }

    /// Makes the cell of one bit with the logic that its plan asks for.
    fn cell(
        &mut self,
        rewriter: &Rewriter<'m>,
        storage: Storage<'m>,
    ) -> Result<Value<'m>, PassFailure> {
        let Storage { name, held, pins } = storage;
        let plan = self.plan(&name, pins.demand())?;
        let StoragePins {
            clock,
            reset,
            enable,
            data,
            ..
        } = pins;
        let mut data = self.nets.data(rewriter, &data);
        let mut enable = vec![enable];
        let mut reset = reset;
        if plan.holds_in_logic {
            let select = self.nets.condition(rewriter, &enable, Polarity::Positive);
            let held = self.nets.bit(rewriter, held);
            data = rewriter.mux(select, data, held);
            enable = vec![Vec::new()];
        }
        if plan.resets_in_logic {
            if let Some((value, condition)) = reset.take() {
                let level = match value {
                    true => Polarity::Positive,
                    false => Polarity::Negative,
                };
                let control = self.nets.condition(rewriter, &condition, level);
                data = match value {
                    true => rewriter.or(&[data, control]),
                    false => rewriter.and(&[data, control]),
                };
                enable = either(enable, &condition);
            }
        }
        let mut reset = reset.map(|(_, condition)| condition);
        if let RegisterType::FlipFlop {
            reset: Some(pin), ..
        } = plan.kind
        {
            if let (ResetRank::BelowEnable, Some(condition)) = (pin.rank, &mut reset) {
                match without(condition, &enable[0]) {
                    Some(ungated) => *condition = ungated,
                    None => enable = either(enable, condition),
                }
            }
        }
        if plan.is_inverted {
            data = self.nets.inverted(rewriter, data);
        }
        let pins = plan.kind.pins().into_iter().map(|pin| {
            let net = match (pin, plan.kind.polarity(pin)) {
                (RegisterPin::Data, _) => data,
                (RegisterPin::Clock, polarity) => {
                    let clock = clock.expect("only a flip-flop has a clock pin");
                    self.nets
                        .condition(rewriter, &vec![vec![clock.into()]], polarity)
                }
                (RegisterPin::Enable, polarity) => self.nets.condition(rewriter, &enable, polarity),
                (RegisterPin::Reset, polarity) => {
                    let condition = reset.take().unwrap_or_default();
                    self.nets.condition(rewriter, &condition, polarity)
                }
            };
            (pin.name().to_owned(), net)
        });
        let cell = Cell {
            module: plan.kind.to_string(),
            inputs: pins.collect(),
            outputs: vec![(RegisterType::OUTPUT.to_owned(), 1)],
            parameters: Vec::new(),
        };
        let output = rewriter.instance(self.declarations, &name, &cell)[0];
        let net = match plan.kind {
            RegisterType::FlipFlop { .. } => rewriter.initialised(output, plan.starts_high),
            RegisterType::Latch { .. } => output,
        };
        Ok(match plan.is_inverted {
            true => self.nets.inverted(rewriter, net),
            false => net,
        })
    }
}

impl StoragePins<'_> {
    fn demand(&self) -> Demand {
        let level = |condition: &[Vec<Clause<'_>>]| {
            single_literal(condition).map_or(Polarity::Positive, polarity)
        };
        let enable = std::slice::from_ref(&self.enable);
        let Some(clock) = self.clock else {
            return Demand::Latch {
                enable: level(enable),
            };
        };
        Demand::FlipFlop {
            clock: polarity(clock),
            enable: (!self.enable.is_empty()).then(|| level(enable)),
            reset: self.reset.as_ref().map(|(value, condition)| ResetDemand {
                is_asynchronous: self.is_asynchronous,
                polarity: level(condition),
                value: *value,
            }),
            start: self.start,
        }
    }
}

/// The register bits that are constant or equal to another one, with the bit that takes
/// their place. Both bits have a reader. A register that resets to a variable stays out.
pub(super) fn shared_bits<'m>(
    module: HwModule<'m>,
    rewriter: &Rewriter<'m>,
    muxes: &Muxes<'m>,
) -> Result<HashMap<Bit<'m>, Bit<'m>>, PassFailure> {
    let api = rewriter.api();
    let mut words = Vec::new();
    for operation in module.operation().body() {
        let Some(OpKind::Register(register)) = OpKind::read(operation) else {
            continue;
        };
        let resets_to_constant = register.reset.is_none_or(|reset| {
            let mut value = Bit::all(api, reset.value);
            value.all(|bit| bit.constant().is_some())
        });
        if resets_to_constant {
            words.push(read_register(rewriter, muxes, operation, &register)?);
        }
    }
    let shared = Shared::among(&mut words);
    let mut kept = HashMap::new();
    let mut replaced = HashMap::new();
    let bits = words.iter().flat_map(|word| &word.bits);
    for held in bits.map(|storage| storage.held) {
        if !muxes.is_read(held) {
            continue;
        }
        let source = match shared.source(held) {
            Bit::Constant(constant) => Bit::Constant(constant),
            source => *kept.entry(source).or_insert(held),
        };
        if source != held {
            replaced.insert(held, source);
        }
    }
    Ok(replaced)
}

fn read_register<'m>(
    rewriter: &Rewriter<'m>,
    muxes: &Muxes<'m>,
    operation: Operation<'m>,
    register: &Register<'m>,
) -> Result<StorageWord<'m>, PassFailure> {
    let api = rewriter.api();
    let word = operation.results()[0];
    let width = word.width(api);
    let name = register.name.filter(|name| !name.is_empty());
    let name = name.unwrap_or("register");
    let preset = register.preset.as_ref().map(|preset| preset.value());
    let literal = |signal| Literal::of(api, Bit::of(api, signal, 0), true);
    let clock = literal(register.clock);
    let enable = register.enable.map(literal);
    let mut selected = None;
    let mut bits = Vec::new();
    for index in 0..width {
        let mut next = register.next;
        let mut enable = Vec::from_iter(enable.map(Clause::from));
        let mut reset = None;
        let mut is_asynchronous = false;
        if let Some(source) = register.reset {
            let condition = vec![vec![literal(source.signal).into()]];
            match (source.kind, Bit::of(api, source.value, index).constant()) {
                (kind, Some(value)) => {
                    is_asynchronous = kind == ResetKind::Asynchronous;
                    reset = Some((value, condition));
                }
                (ResetKind::Synchronous, None) => {
                    enable.clear();
                    next = *selected.get_or_insert_with(|| {
                        let otherwise = match register.enable {
                            Some(enable) => rewriter.mux(enable, register.next, word),
                            None => register.next,
                        };
                        rewriter.mux(source.signal, source.value, otherwise)
                    });
                }
                (ResetKind::Asynchronous, None) => {
                    let register = name.to_owned();
                    return Err(PassFailure::AsynchronousLoad { register });
                }
            }
        }
        let held = Bit::Signal { value: word, index };
        let mut pins = Pins {
            reset,
            enable,
            data: Data::Bit(Bit::of(api, next, index)),
        };
        muxes.absorb(&mut pins, held, !is_asynchronous);
        bits.push(Storage {
            name: bit_name(name, index, width),
            held,
            pins: StoragePins {
                clock: Some(clock),
                reset: pins.reset,
                is_asynchronous,
                enable: pins.enable,
                data: pins.data,
                start: preset.as_ref().map(|preset| preset.bit(index.into())),
            },
        });
    }
    Ok(StorageWord {
        operation,
        name: name.to_owned(),
        bits,
    })
}

fn read_latch<'m>(latch: Operation<'m>, name: &str) -> StorageWord<'m> {
    let api = latch.api;
    let &[enable, data] = latch.operands().as_slice() else {
        unreachable!("a latch has an enable and data")
    };
    let word = latch.results()[0];
    let enable = Literal::of(api, Bit::of(api, enable, 0), true);
    let bits = Bit::all(api, data).zip(0..).map(|(data, index)| Storage {
        name: bit_name(name, index, word.width(api)),
        held: Bit::Signal { value: word, index },
        pins: StoragePins {
            clock: None,
            reset: None,
            is_asynchronous: false,
            enable: vec![enable.into()],
            data: Data::Bit(data),
            start: None,
        },
    });
    StorageWord {
        operation: latch,
        name: name.to_owned(),
        bits: bits.collect(),
    }
}

fn polarity(literal: Literal<'_>) -> Polarity {
    match literal.active {
        true => Polarity::Positive,
        false => Polarity::Negative,
    }
}

/// The condition that one of two conditions holds.
fn either<'m>(left: Condition<'m>, right: &Condition<'m>) -> Condition<'m> {
    if left.iter().any(Vec::is_empty) {
        return vec![Vec::new()];
    }
    let mut products = left;
    products.extend_from_slice(right);
    products
}

/// The part of a condition next to `clauses`, if all of its products contain them.
fn without<'m>(condition: &Condition<'m>, clauses: &[Clause<'m>]) -> Option<Condition<'m>> {
    let products = condition.iter().map(|product| {
        let contains_all = clauses.iter().all(|clause| product.contains(clause));
        contains_all.then(|| {
            let rest = product.iter().filter(|clause| !clauses.contains(clause));
            rest.cloned().collect()
        })
    });
    products.collect()
}

pub(super) fn bit_name(word: &str, index: u32, width: u32) -> String {
    match width {
        1 => word.to_owned(),
        _ => format!("{word}[{index}]"),
    }
}

/// The word of `bits`, which has the least significant one first.
fn word_of<'m>(rewriter: &Rewriter<'m>, mut bits: Vec<Value<'m>>, name: &str) -> Value<'m> {
    bits.reverse();
    let word = match bits.as_slice() {
        [bit] => *bit,
        bits => rewriter.concat(bits),
    };
    rewriter.suggest_name(word, name);
    word
}
