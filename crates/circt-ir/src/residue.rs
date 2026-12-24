use std::fmt;

use crate::operation::{Location, Operation, Value};
use crate::pass::Unit;
use crate::view::{HwModule, Op};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResidueCause {
    SensitivityList,
    Latch { signal: String },
    PortType { port: String },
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
            ResidueCause::SensitivityList => write!(
                formatter,
                "{module} keeps an `llhd.process` from {location}. \
                 CIRCT does not lower an explicit level-sensitive list, even a complete one. \
                 Use `always @(*)`."
            ),
            ResidueCause::Latch { signal } => write!(
                formatter,
                "{module} infers a latch for `{signal}` from {location}. \
                 Assign `{signal}` on every path through its block, or register it on a clock edge."
            ),
            ResidueCause::PortType { port } => write!(
                formatter,
                "{module} has port `{port}` from {location} with a type outside the synthesisable set. \
                 Declare it as an `input` or `output` of a packed type."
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
    pub fn as_slice(&self) -> &[Residue] {
        &self.0
    }

    pub(crate) fn find(design: Operation<'_>) -> Option<Self> {
        let residues: Vec<_> = design.body().flat_map(find_in_top_level).collect();
        (!residues.is_empty()).then_some(Self(residues))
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
    let unlowered: Vec<_> = operation
        .body()
        .filter(|operation| Op::read(*operation).is_none())
        .collect();
    let mut residues: Vec<_> = unlowered
        .iter()
        .filter_map(|operation| Some(residue(root_cause(*operation)?, operation.location())))
        .collect();
    if residues.is_empty() {
        let first = unlowered.first();
        residues.extend(first.map(|first| residue(unsupported(*first), first.location())));
    }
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

fn root_cause(operation: Operation<'_>) -> Option<ResidueCause> {
    match operation.name() {
        "llhd.process" if waits_on_levels_first(operation) => Some(ResidueCause::SensitivityList),
        "llhd.process" => Some(unsupported(operation)),
        "llhd.sig" => latch(operation),
        _ => None,
    }
}

fn waits_on_levels_first(process: Operation<'_>) -> bool {
    let first_after_entry = process
        .block_terminator()
        .successor()
        .and_then(|block| process.in_block(block).next());
    first_after_entry.is_some_and(|operation| {
        if operation.name() != "llhd.wait" {
            return false;
        }
        let [_, delay, observed, past_values] = operation.operand_segments();
        delay.is_empty() && !observed.is_empty() && past_values.is_empty()
    })
}

fn latch(signal: Operation<'_>) -> Option<ResidueCause> {
    let name = signal.string("name")?;
    let mut enables = Vec::new();
    for result in signal.results() {
        collect_drive_enables(signal, result, &mut enables);
    }
    let holds_its_value = |enable: &Option<Value<'_>>| {
        enable.is_some_and(|enable| {
            enable
                .defining_operation(signal.api)
                .is_none_or(|driver| driver.name() != "llhd.process")
        })
    };
    (!enables.is_empty() && enables.iter().all(holds_its_value)).then(|| ResidueCause::Latch {
        signal: name.to_owned(),
    })
}

fn collect_drive_enables<'m>(
    signal: Operation<'m>,
    reference: Value<'m>,
    enables: &mut Vec<Option<Value<'m>>>,
) {
    for user in reference.users(signal.api) {
        match user.name() {
            "llhd.assign" => enables.push(user.operands().get(2).copied()),
            "llhd.drv" => enables.push(user.operands().get(3).copied()),
            "llhd.sig.extract"
            | "llhd.sig.array_get"
            | "llhd.sig.array_slice"
            | "llhd.sig.struct_extract" => {
                for part in user.results() {
                    collect_drive_enables(signal, part, enables);
                }
            }
            _ => {}
        }
    }
}
