use std::collections::{HashMap, HashSet, VecDeque};
use std::iter;

use crate::ffi::Api;
use crate::known_bits::{constant, extent};
use crate::operation::{Operation, Value};
use crate::product::{Factor, Product};
use crate::target::{Picoseconds, TargetCosts};
use crate::view::{HwModule, OpKind, Type};

/// The word-level static timing of a module. Its slowest path sets the required
/// time of every path end. The words of a combinational cycle have no slack.
pub(crate) struct Timing<'m> {
    api: &'static Api,
    operators: HashMap<Value<'m>, Operator>,
    slowest: Picoseconds,
}

/// An op that paths run through, under its first result.
#[derive(Clone, Copy)]
struct Operator {
    delay: Picoseconds,
    arrival: Picoseconds,
    required: Picoseconds,
}

impl<'m> Timing<'m> {
    pub(crate) fn of(costs: &dyn TargetCosts, module: HwModule<'m>) -> Self {
        let mut timing = Self {
            api: module.operation().api,
            operators: HashMap::new(),
            slowest: Picoseconds(u64::MAX),
        };
        let operations = in_path_order(costs, module);
        for operation in &operations {
            timing.admit(costs, *operation);
            timing.raise_arrival(*operation);
        }
        timing.slowest = module
            .operation()
            .body()
            .filter(|operation| timing.operator(*operation).is_none())
            .flat_map(Operation::operands)
            .map(|end| timing.arrival(end))
            .max()
            .unwrap_or_default();
        timing.settle(operations);
        timing
    }

    /// When the value is stable. A value that starts a path arrives at zero.
    pub(crate) fn arrival(&self, value: Value<'m>) -> Picoseconds {
        let driver = value.defining_operation(self.api);
        let operator = driver.and_then(|driver| self.operator(driver));
        operator.map_or(Picoseconds(0), |operator| operator.arrival)
    }

    /// Whether the result of `operation` may arrive at `arrival` instead, so that
    /// no path becomes slower than the slowest one.
    pub(crate) fn allows(&self, operation: Operation<'m>, arrival: Picoseconds) -> bool {
        let operator = self
            .operator(operation)
            .expect("a path runs through the op");
        arrival <= operator.arrival.max(operator.required)
    }

    /// Takes in a rewrite that made the ops `made`, drivers first, and gave `values`
    /// to the readers of the ops that it replaced.
    pub(crate) fn follow(
        &mut self,
        costs: &dyn TargetCosts,
        made: &[Operation<'m>],
        values: &[Value<'m>],
    ) {
        for operation in made {
            self.admit(costs, *operation);
        }
        let readers = values.iter().flat_map(|value| value.users(self.api));
        let drivers = made
            .iter()
            .flat_map(|operation| operation.operands())
            .chain(values.iter().copied())
            .filter_map(|value| value.defining_operation(self.api));
        self.settle(made.iter().copied().chain(readers).chain(drivers).collect());
    }

    fn admit(&mut self, costs: &dyn TargetCosts, operation: Operation<'m>) {
        if let Some(delay) = delay(costs, operation) {
            let operator = Operator {
                delay,
                arrival: Picoseconds(0),
                required: self.slowest,
            };
            self.operators.insert(operation.results()[0], operator);
        }
    }

    /// Moves arrivals up and required times down until they fit each other.
    fn settle(&mut self, operations: Vec<Operation<'m>>) {
        let api = self.api;
        let mut pending: VecDeque<_> = operations.iter().copied().collect();
        while let Some(operation) = pending.pop_front() {
            if self.raise_arrival(operation) {
                let results = operation.results().into_iter();
                pending.extend(results.flat_map(|result| result.users(api)));
            }
        }
        let mut pending: VecDeque<_> = operations.into_iter().rev().collect();
        while let Some(operation) = pending.pop_front() {
            if self.lower_required(operation) {
                let operands = operation.operands().into_iter();
                pending.extend(operands.filter_map(|operand| operand.defining_operation(api)));
            }
        }
    }

    fn raise_arrival(&mut self, operation: Operation<'m>) -> bool {
        let Some(operator) = self.operator(operation) else {
            return false;
        };
        let operands = operation.operands().into_iter();
        let latest = operands.map(|operand| self.arrival(operand)).max();
        let arrival = (latest.unwrap_or_default() + operator.delay).min(self.slowest);
        let rises = arrival > operator.arrival;
        if rises {
            let operator = Operator {
                arrival,
                ..operator
            };
            self.operators.insert(operation.results()[0], operator);
        }
        rises
    }

    fn lower_required(&mut self, operation: Operation<'m>) -> bool {
        let Some(operator) = self.operator(operation) else {
            return false;
        };
        let results = operation.results().into_iter();
        let readers = results.flat_map(|result| result.users(self.api));
        let required = readers
            .filter_map(|reader| self.operator(reader))
            .map(|reader| reader.required.saturating_sub(reader.delay))
            .min()
            .unwrap_or(self.slowest);
        let falls = required < operator.required;
        if falls {
            let operator = Operator {
                required,
                ..operator
            };
            self.operators.insert(operation.results()[0], operator);
        }
        falls
    }

    /// An op without operands, such as a constant, starts a path.
    fn operator(&self, operation: Operation<'m>) -> Option<Operator> {
        let first = *operation.results().first()?;
        let drives = !operation.operands().is_empty();
        drives
            .then(|| self.operators.get(&first).copied())
            .flatten()
    }
}

/// The ops of a module, each after its drivers where no cycle prevents that.
fn in_path_order<'m>(costs: &dyn TargetCosts, module: HwModule<'m>) -> Vec<Operation<'m>> {
    let api = module.operation().api;
    let mut visited = HashSet::new();
    let mut ordered = Vec::new();
    let mut enter = |operation: Operation<'m>| {
        let first = *operation.results().first()?;
        let is_new = visited.insert(first);
        (is_new && delay(costs, operation).is_some()).then(|| (operation, operation.operands()))
    };
    for start in module.operation().body() {
        let mut stack: Vec<_> = enter(start).into_iter().collect();
        while let Some((operation, drivers)) = stack.last_mut() {
            match drivers.pop() {
                Some(value) => stack.extend(value.defining_operation(api).and_then(&mut enter)),
                None => {
                    ordered.push(*operation);
                    stack.pop();
                }
            }
        }
    }
    ordered
}

/// Returns `None` for an op that ends the paths to it and starts new ones.
fn delay(costs: &dyn TargetCosts, operation: Operation<'_>) -> Option<Picoseconds> {
    let api = operation.api;
    let operands = operation.operands();
    let result = || bits(api, operation.results()[0]);
    let widest = || operands.iter().map(|value| bits(api, *value)).max();
    let is_constant = |value: &Value<'_>| constant(api, *value).is_some();
    let variables = || operands.iter().filter(|value| !is_constant(value)).count();
    let gates = |inputs: usize| {
        let levels = inputs.next_power_of_two().ilog2();
        costs.gates(result(), 1).delay * levels.into()
    };
    let compare = || match variables() {
        0 | 1 => costs.comparison_with_constant(widest().unwrap_or(0)).delay,
        _ => costs.comparison(widest().unwrap_or(0)).delay,
    };
    Some(match OpKind::read(operation)? {
        OpKind::Add | OpKind::Sub => {
            let single_bits = operands.iter().filter(|value| bits(api, **value) == 1);
            let carry_in = single_bits.count().min(1);
            sum(costs, result(), (operands.len() - carry_in).max(2))
        }
        OpKind::ICmp(_) => compare(),
        OpKind::ArrayGet => {
            let choices = array_length(api, operands[0]);
            costs.mux(result()).delay * u64::from(choices.next_power_of_two().ilog2().div_ceil(2))
        }
        OpKind::Mux if variables() < 2 => Picoseconds(0),
        OpKind::Mux => costs.choices(result(), 1).delay,
        OpKind::And | OpKind::Or | OpKind::Xor | OpKind::TruthTable(_) => gates(variables()),
        OpKind::Parity => gates(bits(api, operands[0]) as usize),
        OpKind::Shl | OpKind::ShrU | OpKind::ShrS if !is_constant(&operands[1]) => {
            shift(costs, result())
        }
        OpKind::Mul => product(costs, api, &operands),
        OpKind::DivU | OpKind::DivS | OpKind::ModU | OpKind::ModS => {
            let stage = costs.adder(result()).before(costs.mux(result()));
            stage.delay * result().into()
        }
        OpKind::MemoryRead(port) => {
            let memory = port.memory.defining_operation(api)?;
            match OpKind::read(memory)? {
                OpKind::Memory(memory) if memory.read_latency == 0 => {
                    costs.memory(memory.depth, memory.width).delay
                }
                _ => return None,
            }
        }
        OpKind::Wire { .. }
        | OpKind::Bitcast
        | OpKind::ArrayCreate
        | OpKind::ArrayConcat
        | OpKind::ArraySlice
        | OpKind::ArrayInject
        | OpKind::StructCreate
        | OpKind::StructExtract { .. }
        | OpKind::StructInject { .. }
        | OpKind::StructExplode
        | OpKind::UnionCreate { .. }
        | OpKind::UnionExtract { .. }
        | OpKind::Shl
        | OpKind::ShrU
        | OpKind::ShrS
        | OpKind::Extract { .. }
        | OpKind::Concat
        | OpKind::Replicate
        | OpKind::Reverse => Picoseconds(0),
        OpKind::Constant(_)
        | OpKind::AggregateConstant(_)
        | OpKind::Instance { .. }
        | OpKind::Output
        | OpKind::Register(_)
        | OpKind::Memory(_)
        | OpKind::MemoryWrite(_)
        | OpKind::MemoryReadWrite(_)
        | OpKind::ClockGate { .. }
        | OpKind::ClockMux
        | OpKind::ClockInverter
        | OpKind::ClockDivider { .. }
        | OpKind::ConstantClock(_)
        | OpKind::ToClock
        | OpKind::FromClock => return None,
    })
}

/// The delay of a sum of `count` values. Each level of LUTs makes two values of
/// three. A single bit takes the carry input and does not count.
pub(crate) fn sum(costs: &dyn TargetCosts, width: u32, count: usize) -> Picoseconds {
    if count < 2 {
        return Picoseconds(0);
    }
    let levels = iter::successors(Some(count), |count| (*count > 2).then(|| count - count / 3));
    costs.mux(width).delay * (levels.count() as u64 - 1) + costs.adder(width).delay
}

/// The delay of a shift by a variable amount, with four choices for each LUT level.
pub(crate) fn shift(costs: &dyn TargetCosts, width: u32) -> Picoseconds {
    let stages = width.next_power_of_two().ilog2();
    costs.mux(width).delay * stages.div_ceil(2).into()
}

/// The delay of a product of `values`, which are not empty.
pub(crate) fn product(
    costs: &dyn TargetCosts,
    api: &'static Api,
    values: &[Value<'_>],
) -> Picoseconds {
    let width = values[0].width(api);
    let mut partial = extent(api, values[0]);
    let mut total = Picoseconds(0);
    for value in &values[1..] {
        let Some(factor) = Factor::of(api, *value) else {
            return Picoseconds(0);
        };
        let product = Product::new(partial, factor, width);
        total = total + multiplier(costs, &product);
        partial = product.extent();
    }
    total
}

pub(crate) fn multiplier(costs: &dyn TargetCosts, product: &Product) -> Picoseconds {
    let in_dsps = product.in_dsps(costs);
    in_dsps.unwrap_or_else(|| product.in_luts(costs)).delay
}

fn bits(api: &'static Api, value: Value<'_>) -> u32 {
    match Type::of(api, value) {
        Some(Type::Integer { .. }) => extent(api, value).width,
        ty => ty.map_or(0, |ty| ty.width() as u32),
    }
}

fn array_length(api: &'static Api, array: Value<'_>) -> u64 {
    match Type::of(api, array) {
        Some(Type::Array { length, .. }) => length,
        _ => unreachable!("a verified array_get reads an array"),
    }
}
