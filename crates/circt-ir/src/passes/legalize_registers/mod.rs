mod nets;
mod pins;
mod plan;

use std::collections::HashMap;
use std::sync::Arc;

use nets::{Condition, Nets};
use pins::{Literal, Pins};
use plan::{Demand, Plan, ResetDemand};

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
/// reset. A register without a preset starts with zero.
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

/// The nets around one bit.
struct Surroundings<'m> {
    clock: Option<Literal<'m>>,
    reset: Option<(bool, Condition<'m>)>,
    enable: Vec<Literal<'m>>,
    data: Bit<'m>,
    held: Bit<'m>,
    starts_high: bool,
}

impl<'m> Legalizer<'_, '_, 'm> {
    /// Reads all registers before it replaces the first one, because the pins of one
    /// can refer to another.
    fn legalize(
        &mut self,
        module: HwModule<'m>,
        rewriter: &mut Rewriter<'m>,
    ) -> Result<(), PassFailure> {
        let operations: Vec<_> = module.operation().body().collect();
        let mut mapped = Vec::new();
        for operation in operations {
            rewriter.insert_before(operation, operation);
            let word = match OpKind::read(operation) {
                Some(OpKind::Register(register)) => {
                    self.register(rewriter, operation, &register)?
                }
                Some(OpKind::Instance { name, module }) if module.starts_with(HwModule::LATCH) => {
                    self.latch(rewriter, operation, name)?
                }
                _ => continue,
            };
            mapped.push((operation, word));
        }
        for (operation, word) in mapped {
            unsafe { rewriter.replace(operation, word) };
        }
        Ok(())
    }

    fn register(
        &mut self,
        rewriter: &Rewriter<'m>,
        operation: Operation<'m>,
        register: &Register<'m>,
    ) -> Result<Value<'m>, PassFailure> {
        let api = rewriter.api();
        let held = operation.results()[0];
        let width = held.width(api);
        let name = register.name.filter(|name| !name.is_empty());
        let name = name.unwrap_or("register");
        let preset = register.preset.as_ref().map(|preset| preset.value());
        let preset = preset.unwrap_or_default();
        let clock = Literal::of(api, Bit::of(api, register.clock, 0), true);
        let enable = register
            .enable
            .map(|enable| Literal::of(api, Bit::of(api, enable, 0), true));
        let mut selected = None;
        let mut bits = Vec::new();
        for index in 0..width {
            let mut pins = Pins::default();
            let mut next = register.next;
            pins.enable.extend(enable);
            let mut asynchronous = None;
            if let Some(reset) = register.reset {
                let signal = Literal::of(api, Bit::of(api, reset.signal, 0), true);
                match (reset.kind, Bit::of(api, reset.value, index).constant()) {
                    (ResetKind::Synchronous, Some(value)) => {
                        pins.reset = Some((value, vec![vec![signal]]));
                    }
                    (ResetKind::Synchronous, None) => {
                        pins.enable.clear();
                        next = *selected.get_or_insert_with(|| {
                            let otherwise = match register.enable {
                                Some(enable) => rewriter.mux(enable, register.next, held),
                                None => register.next,
                            };
                            rewriter.mux(reset.signal, reset.value, otherwise)
                        });
                    }
                    (ResetKind::Asynchronous, Some(value)) => {
                        asynchronous = Some((value, vec![vec![signal]]));
                    }
                    (ResetKind::Asynchronous, None) => {
                        let register = name.to_owned();
                        return Err(PassFailure::AsynchronousLoad { register });
                    }
                }
            }
            let held = Bit::Signal { value: held, index };
            pins.absorb(api, Bit::of(api, next, index), held, asynchronous.is_none());
            let is_asynchronous = asynchronous.is_some();
            let surroundings = Surroundings {
                clock: Some(clock),
                reset: asynchronous.or(pins.reset),
                enable: pins.enable,
                data: pins.data,
                held,
                starts_high: preset.bit(index.into()),
            };
            let plan = self.plan(name, surroundings.demand(is_asynchronous))?;
            let name = bit_name(name, index, width);
            bits.push(self.cell(rewriter, &name, plan, surroundings));
        }
        Ok(word_of(rewriter, bits, name))
    }

    fn latch(
        &mut self,
        rewriter: &Rewriter<'m>,
        latch: Operation<'m>,
        name: &str,
    ) -> Result<Value<'m>, PassFailure> {
        let api = rewriter.api();
        let &[enable, data] = latch.operands().as_slice() else {
            unreachable!("a latch has an enable and data")
        };
        let held = latch.results()[0];
        let enable = Literal::of(api, Bit::of(api, enable, 0), true);
        let demand = Demand::Latch {
            enable: polarity(enable),
        };
        let plan = self.plan(name, demand)?;
        let bits = Bit::all(api, data).zip(0..).map(|(data, index)| {
            let surroundings = Surroundings {
                clock: None,
                reset: None,
                enable: vec![enable],
                data,
                held: Bit::Signal { value: held, index },
                starts_high: false,
            };
            let name = bit_name(name, index, held.width(api));
            self.cell(rewriter, &name, plan, surroundings)
        });
        let bits = bits.collect();
        Ok(word_of(rewriter, bits, name))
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

    /// Makes the cell of `plan` with the logic that the plan asks for.
    fn cell(
        &mut self,
        rewriter: &Rewriter<'m>,
        name: &str,
        plan: Plan,
        surroundings: Surroundings<'m>,
    ) -> Value<'m> {
        let Surroundings {
            clock,
            reset,
            enable,
            data,
            held,
            starts_high,
        } = surroundings;
        let mut data = self.nets.bit(rewriter, data);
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
                    self.nets.condition(rewriter, &vec![vec![clock]], polarity)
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
        let output = rewriter.instance(self.declarations, name, &cell)[0];
        let net = match plan.kind {
            RegisterType::FlipFlop { .. } => {
                rewriter.initialised(output, starts_high != plan.is_inverted)
            }
            RegisterType::Latch { .. } => output,
        };
        match plan.is_inverted {
            true => self.nets.inverted(rewriter, net),
            false => net,
        }
    }
}

impl Surroundings<'_> {
    fn demand(&self, is_asynchronous: bool) -> Demand {
        let single = |condition: &[Vec<Literal<'_>>]| match condition {
            [literals] => match literals.as_slice() {
                [literal] => polarity(*literal),
                _ => Polarity::Positive,
            },
            _ => Polarity::Positive,
        };
        let clock = self
            .clock
            .expect("only a flip-flop has a demand of this kind");
        Demand::FlipFlop {
            clock: polarity(clock),
            enable: match self.enable.as_slice() {
                [] => None,
                [literal] => Some(polarity(*literal)),
                _ => Some(Polarity::Positive),
            },
            reset: self.reset.as_ref().map(|(value, condition)| ResetDemand {
                is_asynchronous,
                polarity: single(condition),
                value: *value,
            }),
            starts_high: self.starts_high,
        }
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

/// The part of a condition next to `literals`, if all of its products contain them.
fn without<'m>(condition: &Condition<'m>, literals: &[Literal<'m>]) -> Option<Condition<'m>> {
    let products = condition.iter().map(|product| {
        let contains_all = literals.iter().all(|literal| product.contains(literal));
        contains_all.then(|| {
            let rest = product.iter().filter(|literal| !literals.contains(literal));
            rest.copied().collect()
        })
    });
    products.collect()
}

fn bit_name(word: &str, index: u32, width: u32) -> String {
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
