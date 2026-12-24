use std::fmt;

use crate::operation::{Location, Operation};
use crate::pass::Unit;
use crate::view::{HwModule, Op};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResidueCause {
    CombinationalCycle { signal: Option<String> },
    MultipleDrivers { signal: String },
    PortType { port: String },
    SetAndReset { register: String },
    UnclockedMemory { memory: String },
    PresetMemoryClocks { memory: String },
    Power,
    Unsupported { op: String },
}

/// A construct outside the synthesisable hw, comb and seq ops. `module` is
/// `None` for an op outside every hw module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Residue {
    pub module: Option<String>,
    pub cause: ResidueCause,
    pub location: Option<Location>,
}

impl fmt::Display for Residue {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let module = self.module.as_deref().unwrap_or("The design");
        let location = match &self.location {
            Some(location) => location.to_string(),
            None => "an unknown location".to_owned(),
        };
        match &self.cause {
            ResidueCause::CombinationalCycle { signal } => {
                let signal = match signal {
                    Some(signal) => format!("`{signal}`"),
                    None => "an unnamed signal".to_owned(),
                };
                write!(
                    formatter,
                    "{module} computes {signal} from {location} from its own value. \
                     Assign it on every path through its block, or register it on a clock edge."
                )
            }
            ResidueCause::MultipleDrivers { signal } => write!(
                formatter,
                "{module} drives `{signal}` from {location} more than once. \
                 Select between the drivers with one multiplexer."
            ),
            ResidueCause::SetAndReset { register } => write!(
                formatter,
                "{module} gives `{register}` from {location} both an asynchronous set and an asynchronous reset. \
                 Keep one of them."
            ),
            ResidueCause::UnclockedMemory { memory } => write!(
                formatter,
                "{module} writes memory `{memory}` at {location} without a clock edge. \
                 Write it in an `always` block with a clock edge."
            ),
            ResidueCause::PresetMemoryClocks { memory } => write!(
                formatter,
                "{module} writes memory `{memory}` from {location} on several clocks, and also clears or initialises it. \
                 Write it on one clock, or remove the clear and the initial contents."
            ),
            ResidueCause::Power => write!(
                formatter,
                "{module} raises a value to a power that is not constant at {location}. \
                 Multiply, or shift when the base is a power of two."
            ),
            ResidueCause::PortType { port } => write!(
                formatter,
                "{module} has port `{port}` from {location} with a type outside the synthesisable set. \
                 Declare it as an `input` or an `output` of a packed type."
            ),
            ResidueCause::Unsupported { op } => write!(
                formatter,
                "{module} keeps `{op}` from {location}, outside the synthesisable hw, comb and seq ops. \
                 Rewrite that construct as combinational logic, a flip-flop or a memory."
            ),
        }
    }
}

/// The causes that a design is not synthesisable, never empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Residues(Vec<Residue>);

impl Residues {
    pub(crate) fn new(residues: Vec<Residue>) -> Option<Self> {
        (!residues.is_empty()).then_some(Self(residues))
    }

    pub fn as_slice(&self) -> &[Residue] {
        &self.0
    }

    pub(crate) fn find(design: Operation<'_>) -> Option<Self> {
        Self::new(design.body().flat_map(find_in_top_level).collect())
    }
}

impl fmt::Display for Residues {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, residue) in self.0.iter().enumerate() {
            if index > 0 {
                writeln!(formatter)?;
            }
            write!(formatter, "{residue}")?;
        }
        Ok(())
    }
}

fn find_in_top_level(operation: Operation<'_>) -> Vec<Residue> {
    if operation.name() == HwModule::DECLARATION {
        return Vec::new();
    }
    if operation.name() != HwModule::OP {
        return vec![Residue {
            module: None,
            cause: unsupported(operation),
            location: operation.location(),
        }];
    }
    let module = HwModule::new(operation);
    let residue = |cause, location| Residue {
        module: Some(module.name().to_owned()),
        cause,
        location,
    };
    let first_unsupported = operation
        .body()
        .find(|operation| Op::read(*operation).is_none())
        .map(|operation| residue(unsupported(operation), operation.location()));
    let mut residues = Vec::from_iter(first_unsupported);
    residues.extend(module.untyped_ports().map(|(port, location)| {
        let port = port.to_owned();
        residue(ResidueCause::PortType { port }, location)
    }));
    residues
}

fn unsupported(operation: Operation<'_>) -> ResidueCause {
    ResidueCause::Unsupported {
        op: operation.name().to_owned(),
    }
}
