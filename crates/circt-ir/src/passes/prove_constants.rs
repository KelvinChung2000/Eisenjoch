use std::collections::{HashMap, HashSet};

use num_bigint::BigUint;

use super::cover_luts::Function;
use super::narrow_state::{states, Narrowing};
use crate::cell::Declarations;
use crate::ffi::Api;
use crate::logic::{Held, Invariants, Literal, Network};
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::reachable_bits::ones;
use crate::rewrite::rewrite_module;
use crate::target::Picoseconds;
use crate::view::{Design, HwModule, Latch, OpKind, Register, ResetKind, Type};

/// Finds the bits that are constant because of a relation between several registers. If
/// a module has several clocks, any set of them can have an edge in a step.
#[derive(Clone)]
pub(super) struct ProveConstants;

impl Pass for ProveConstants {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "prove-constants";
    const SUMMARY: &'static str =
        "Replace register bits, latch bits and words that induction proves constant";

    fn new(_: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self)
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let mut declarations = Declarations::of(&design);
        for module in design.modules() {
            prove_constants(module, &mut declarations);
        }
        Ok(())
    }
}

fn prove_constants<'m>(module: HwModule<'m>, declarations: &mut Declarations<'m>) {
    let machine = Machine::of(module);
    let invariants = Invariants::of(&machine.network, &machine.held);
    let constant_bits = |value: Value<'m>| {
        let bits = machine.words[&value].iter().enumerate();
        let known = bits.filter_map(|(bit, literal)| Some((bit, invariants.value(*literal)?)));
        known.fold([BigUint::ZERO; 2], |[mask, one], (bit, value)| {
            let bit = BigUint::from(1_u8) << bit;
            [mask | &bit, if value { one | bit } else { one }]
        })
    };
    let narrowings = states(module).filter_map(|state| {
        let result = state.results()[0];
        let [constant, one] = constant_bits(result);
        let kept = ones(result.width(state.api)) ^ constant;
        Narrowing::new(state, &kept, &one)
    });
    let narrowings: Vec<_> = narrowings.collect();
    let words = module.operation().body().filter_map(|operation| {
        Function::of(operation).filter(|function| !matches!(function, Function::Constant(_)))?;
        let result = operation.results()[0];
        let [constant, one] = constant_bits(result);
        (constant == ones(result.width(operation.api))).then_some((operation, one))
    });
    let words: Vec<_> = words.collect();
    rewrite_module(module, |rewriter| {
        for (operation, value) in words {
            rewriter.insert_before(operation, operation);
            let width = operation.results()[0].width(rewriter.api());
            let constant = rewriter.constant(width, &value);
            unsafe { rewriter.replace(operation, constant) };
        }
        for narrowing in narrowings {
            narrowing.apply(rewriter, declarations);
        }
    });
}

/// The logic of a module with what its registers and latches hold.
struct Machine<'m> {
    api: &'static Api,
    network: Network,
    words: HashMap<Value<'m>, Vec<Literal>>,
    held: Vec<Held>,
}

impl<'m> Machine<'m> {
    fn of(module: HwModule<'m>) -> Self {
        let api = module.operation().api;
        let mut machine = Self {
            api,
            network: Network::new(Picoseconds(0)),
            words: HashMap::new(),
            held: Vec::new(),
        };
        let mut latches = HashMap::new();
        for state in states(module) {
            let result = state.results()[0];
            let word = machine.free(result);
            match Latch::read(state) {
                Some(_) => latches.insert(result, word),
                None => machine.words.insert(result, word),
            };
        }
        for operation in module.operation().body() {
            for value in operation.results().into_iter().chain(operation.operands()) {
                if matches!(Type::of(api, value), Some(Type::Integer { .. })) {
                    machine.read(value, &latches);
                }
            }
        }
        let registers = || {
            states(module).filter_map(|state| match OpKind::read(state) {
                Some(OpKind::Register(register)) => Some((state.results()[0], register)),
                _ => None,
            })
        };
        let clocks: HashSet<_> = registers().map(|(_, register)| register.clock).collect();
        let mut edges = HashMap::new();
        for (_, register) in registers() {
            let network = &mut machine.network;
            edges
                .entry(register.clock)
                .or_insert_with(|| match clocks.len() {
                    1 => Literal::TRUE,
                    _ => network.leaf(Picoseconds(0), []),
                });
        }
        for (result, register) in registers() {
            machine.hold_register(result, &register, edges[&register.clock]);
        }
        for result in states(module).map(|state| state.results()[0]) {
            if let Some(held) = latches.get(&result) {
                let next = machine.words[&result].clone();
                machine.hold(held, None, &next, Some(&next));
            }
        }
        machine
    }

    fn free(&mut self, value: Value<'m>) -> Vec<Literal> {
        let bits = 0..value.width(self.api);
        bits.map(|_| self.network.leaf(Picoseconds(0), []))
            .collect()
    }

    fn hold(
        &mut self,
        now: &[Literal],
        preset: Option<&BigUint>,
        next: &[Literal],
        between_edges: Option<&[Literal]>,
    ) {
        let bits = now.iter().zip(next).enumerate();
        self.held.extend(bits.map(|(bit, (now, next))| Held {
            now: *now,
            start: preset.is_some_and(|preset| preset.bit(bit as u64)),
            next: *next,
            between_edges: between_edges.map(|word| word[bit]),
        }));
    }

    fn hold_register(&mut self, result: Value<'m>, register: &Register<'m>, edge: Literal) {
        let now = self.words[&result].clone();
        let mut next = self.words[&register.next].clone();
        if let Some(enable) = register.enable {
            next = self.mux(self.words[&enable][0], &next, &now);
        }
        let mut between_edges = None;
        if let Some(reset) = &register.reset {
            let signal = self.words[&reset.signal][0];
            let value = self.words[&reset.value].clone();
            next = self.mux(signal, &value, &next);
            if reset.kind == ResetKind::Asynchronous {
                between_edges = Some(self.mux(signal, &value, &now));
            }
        }
        let otherwise = between_edges.as_ref().unwrap_or(&now).clone();
        let next = self.mux(edge, &next, &otherwise);
        let preset = register.preset.as_ref().map(|preset| preset.value());
        self.hold(&now, preset.as_ref(), &next, between_edges.as_deref());
    }

    fn mux(&mut self, select: Literal, when: &[Literal], otherwise: &[Literal]) -> Vec<Literal> {
        let bits = when.iter().zip(otherwise);
        bits.map(|(when, otherwise)| self.network.mux(select, *when, *otherwise))
            .collect()
    }

    /// Finds the literals of a value after those of the values behind it. A value on a
    /// combinational loop can be anything.
    fn read(&mut self, value: Value<'m>, latches: &HashMap<Value<'m>, Vec<Literal>>) {
        let mut pending = vec![value];
        let mut open = HashSet::new();
        while let Some(value) = pending.last().copied() {
            if self.words.contains_key(&value) {
                pending.pop();
                continue;
            }
            let operation = value.defining_operation(self.api);
            let function = operation.and_then(Function::of);
            let is_latch = latches.contains_key(&value);
            let (Some(operation), true) = (operation, function.is_some() || is_latch) else {
                let word = self.free(value);
                self.words.insert(value, word);
                continue;
            };
            let missing = |operand: &Value<'m>| !self.words.contains_key(operand);
            let missing: Vec<_> = operation.operands().into_iter().filter(missing).collect();
            if missing.is_empty() {
                let word = match function {
                    Some(function) => self.logic(operation, &function),
                    None => self.latch(operation, &latches[&value]),
                };
                self.words.insert(value, word);
                continue;
            }
            open.insert(value);
            for operand in missing {
                if open.contains(&operand) {
                    let word = self.free(operand);
                    self.words.insert(operand, word);
                } else {
                    pending.push(operand);
                }
            }
        }
    }

    fn latch(&mut self, operation: Operation<'m>, held: &[Literal]) -> Vec<Literal> {
        let latch = Latch::read(operation).expect("the operation is a latch");
        let enable = self.words[&latch.enable][0];
        let data = self.words[&latch.data].clone();
        self.mux(enable, &data, held)
    }

    fn logic(&mut self, operation: Operation<'m>, function: &Function) -> Vec<Literal> {
        let operands = operation.operands();
        let widths: Vec<_> = operands.iter().map(|value| value.width(self.api)).collect();
        let words: Vec<_> = operands.iter().map(|value| &self.words[value]).collect();
        let width = operation.results()[0].width(self.api);
        let bits = (0..width).map(|index| {
            let inputs = function.inputs(index, width, &widths).into_iter();
            let inputs = inputs.map(|(operand, bit)| words[operand][bit as usize]);
            let inputs: Vec<_> = inputs.collect();
            let widths: Vec<_> = match function {
                Function::Sum { .. } => widths.iter().map(|_| index + 1).collect(),
                _ => widths.clone(),
            };
            function.build(&mut self.network, index, &widths, &inputs)
        });
        bits.collect()
    }
}
