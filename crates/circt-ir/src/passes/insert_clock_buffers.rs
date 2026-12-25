use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use crate::cell::Declarations;
use crate::operation::{Operation, Value};
use crate::pass::{Pass, PassFailure, PassSetup, SetupError};
use crate::rewrite::rewrite_module;
use crate::technology::{Buffer, Technology};
use crate::view::{Design, Direction, HwModule, OpKind};
use crate::wiring::Bit;

/// Marks an input that wants a clock from a clock buffer.
const SINK: &str = "clkbuf_sink";
/// Marks an output that supplies a buffered clock.
const DRIVER: &str = "clkbuf_driver";

/// Puts the clock buffer of the technology in front of the clock pins, one for each
/// net without a clock buffer, as `clkbufmap` of Yosys does. The attributes in the
/// cell file say which pins those are. A clock that enters a module below the top gets
/// its buffer in the parent. A technology can have no clock buffer.
#[derive(Clone)]
pub(super) struct InsertClockBuffers {
    technology: Arc<Technology>,
}

impl Pass for InsertClockBuffers {
    type Unit<'m> = Design<'m>;

    const NAME: &'static str = "insert-clock-buffers";
    const SUMMARY: &'static str = "Drive the clock pins through clock buffers";

    fn new(setup: &PassSetup<'_>) -> Result<Self, SetupError> {
        Ok(Self {
            technology: setup.technology()?,
        })
    }

    fn run(&self, design: Design<'_>) -> Result<(), PassFailure> {
        let Some(buffer) = &self.technology.clock_buffer else {
            return Ok(());
        };
        let mut declarations = Declarations::of(&design);
        let mut ports = ClockPorts::default();
        let top = design.top()?.name();
        let parents_first = design.instance_counts()?;
        for (module, _) in parents_first.into_iter().rev() {
            let mut clocks = Clocks::of(module, &self.technology, &declarations, &ports);
            if module.name() != top {
                ports.record(module, &clocks);
                clocks.trust_the_inputs_of(module);
            }
            clocks.buffer(module, buffer, &mut declarations);
        }
        Ok(())
    }
}

/// The ports of the modules below the top that a parent has to treat as clock pins, by
/// the names of the module and of the port.
#[derive(Default)]
struct ClockPorts<'m> {
    sinks: HashSet<(&'m str, &'m str)>,
    drivers: HashSet<(&'m str, &'m str)>,
}

impl<'m> ClockPorts<'m> {
    fn record(&mut self, module: HwModule<'m>, clocks: &Clocks<'m>) {
        let api = module.operation().api;
        let pins = clocks.sinks.iter();
        let sinks: HashSet<_> = pins
            .flat_map(|sink| Bit::all(api, sink.operation.operands()[sink.operand]))
            .collect();
        for port in module.ports() {
            let mut bits = Bit::all(api, port.value);
            match port.direction {
                Direction::Input if bits.any(|bit| sinks.contains(&bit)) => {
                    self.sinks.insert((module.name(), port.name));
                }
                Direction::Output if bits.all(|bit| clocks.buffered.contains(&bit)) => {
                    self.drivers.insert((module.name(), port.name));
                }
                _ => {}
            }
        }
    }
}

struct Sink<'m> {
    operation: Operation<'m>,
    operand: usize,
}

/// The clock pins of the instances in one module.
struct Clocks<'m> {
    sinks: Vec<Sink<'m>>,
    /// The bits that come from a clock buffer.
    buffered: HashSet<Bit<'m>>,
}

impl<'m> Clocks<'m> {
    fn of(
        module: HwModule<'m>,
        technology: &Technology,
        declarations: &Declarations<'m>,
        ports: &ClockPorts<'m>,
    ) -> Self {
        let mut clocks = Self {
            sinks: Vec::new(),
            buffered: HashSet::new(),
        };
        for operation in module.operation().body() {
            let Some(OpKind::Instance { module: child, .. }) = OpKind::read(operation) else {
                continue;
            };
            let cell = declarations.cell(operation);
            let marks = |port, attribute, known: &HashSet<_>| match &cell {
                Some(cell) => technology.marks(&cell.module, port, attribute),
                None => known.contains(&(child, port)),
            };
            for (operand, port) in operation.strings("argNames").enumerate() {
                if marks(port, SINK, &ports.sinks) {
                    clocks.sinks.push(Sink { operation, operand });
                }
            }
            for (port, value) in operation.strings("resultNames").zip(operation.results()) {
                if marks(port, DRIVER, &ports.drivers) {
                    clocks.buffered.extend(Bit::all(operation.api, value));
                }
            }
        }
        clocks
    }

    fn trust_the_inputs_of(&mut self, module: HwModule<'m>) {
        for port in module.ports() {
            if port.direction == Direction::Input {
                let bits = Bit::all(module.operation().api, port.value);
                self.buffered.extend(bits);
            }
        }
    }

    fn buffer(self, module: HwModule<'m>, buffer: &Buffer, declarations: &mut Declarations<'m>) {
        let mut outputs: HashMap<Bit<'m>, Value<'m>> = HashMap::new();
        rewrite_module(module, |rewriter| {
            for Sink { operation, operand } in self.sinks {
                rewriter.insert_before(operation, operation);
                let clock = operation.operands()[operand];
                let clock = rewriter.replace_bits(clock, |_, bit, net| {
                    if bit.constant().is_some() || self.buffered.contains(&bit) {
                        return None;
                    }
                    let name = format!("clock_buffer_{}", outputs.len());
                    let output = outputs
                        .entry(bit)
                        .or_insert_with(|| buffer.insert(rewriter, declarations, &name, net));
                    Some(*output)
                });
                operation.set_operand(operand, clock);
            }
        });
    }
}
