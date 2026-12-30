use std::collections::HashMap;
use std::fmt::Write as _;

use super::CellKey;
use crate::cell::Setting;
use crate::lower::lower;
use crate::netlist::{NetlistModule, Trit};
use crate::pass::PassFailure;
use crate::technology::elaboration::Sources;
use crate::technology::template::{Template, FAIL, REPLACE};
use crate::Error;

const TOP: &str = "eisenjoch_cells";
/// The instance of the template in the module that stands for a cell.
pub(in crate::passes) const TEMPLATE_INSTANCE: &str = "cell_";

/// The modules that stand for cells whose templates take them, and which ones these are.
pub(in crate::passes) struct Elaborated {
    /// In MLIR.
    pub(in crate::passes) text: String,
    pub(in crate::passes) is_taken: Vec<bool>,
}

/// Elaborates modules that stand for cells, which have the names of their places, with the
/// template in each one. sv-elab appends the path of the instance to the name of a module
/// that it keeps.
pub(in crate::passes) fn elaborate(
    sources: &Sources,
    stand_ins: &[(String, &Template)],
) -> Result<Elaborated, PassFailure> {
    let mut text = String::new();
    let mut top = format!("module {TOP}();\n");
    for (index, (stand_in, _)) in stand_ins.iter().enumerate() {
        text += stand_in;
        writeln!(top, "  {} u{index}();", module_name(index)).expect("a String takes any text");
    }
    let mut netlist = sources.elaborate(TOP, &format!("{text}{top}endmodule\n"))?;
    let mut verdicts = HashMap::new();
    for module in &mut netlist.modules {
        let name = module.name.split('$').next().unwrap_or_default();
        module.name = name.to_owned();
        verdicts.insert(module.name.clone(), Verdict::of(module));
    }
    let has_template = |name: &str| verdicts[name] != Verdict::Fails;
    netlist.modules.retain(|module| has_template(&module.name));
    let is_taken = stand_ins.iter().enumerate();
    let is_taken = is_taken.map(
        |(index, (_, template))| match &verdicts[&module_name(index)] {
            Verdict::Maps => Ok(true),
            Verdict::Fails => Ok(false),
            Verdict::Variable(wire) => Err(PassFailure::VariableVerdict {
                template: template.header.name.clone(),
                wire: wire.clone(),
            }),
        },
    );
    Ok(Elaborated {
        is_taken: is_taken.collect::<Result<_, _>>()?,
        text: lower(netlist).map_err(Error::Residue)?,
    })
}

pub(in crate::passes) fn module_name(index: usize) -> String {
    format!("eisenjoch_cell_{index}")
}

pub(super) fn stand_in(name: &str, cell: &CellKey, template: &Template) -> String {
    let port = |direction: &str, (name, width): &(String, u32)| {
        format!("{direction} [{}:0] \\{name} ", width - 1)
    };
    let inputs = cell.inputs.iter().map(|input| port("input", input));
    let outputs = cell.outputs.iter().map(|output| port("output", output));
    let ports: Vec<_> = inputs.chain(outputs).collect();
    let names = cell.inputs.iter().chain(&cell.outputs);
    let connections: Vec<_> = names
        .map(|(name, _)| format!(".\\{name} (\\{name} )"))
        .collect();
    let settings = cell.parameters.iter();
    let settings = settings.map(|(name, setting)| (name, literal(setting)));
    let specials = template.specials.iter();
    let specials = specials.map(|(name, _)| (name, cell.surroundings[name].clone()));
    let parameters: Vec<_> = settings
        .chain(specials)
        .map(|(name, value)| format!(".\\{name} ({value})"))
        .collect();
    let parameters = match parameters.is_empty() {
        true => String::new(),
        false => format!("#({}) ", parameters.join(", ")),
    };
    format!(
        "(* keep_hierarchy *) module {name}({});\n  {} {parameters}{TEMPLATE_INSTANCE}({});\nendmodule\n",
        ports.join(", "),
        template.symbol,
        connections.join(", "),
    )
}

pub(in crate::passes) fn literal(setting: &Setting) -> String {
    match setting {
        Setting::Integer(constant) => format!("{}'h{:x}", constant.width, constant.value()),
        Setting::Text(text) => {
            let escaped = text.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\"")
        }
    }
}

/// What a template says about itself in its `_TECHMAP_*` wires.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    Fails,
    Maps,
    /// This wire depends on an input of the cell.
    Variable(String),
}

impl Verdict {
    fn of(module: &NetlistModule) -> Self {
        for signal in &module.signals {
            let name = signal.name.rsplit('.').next().unwrap_or(&signal.name);
            if name != FAIL {
                continue;
            }
            let bits = signal.bits.iter().map(|bit| module.constant(*bit));
            let Some(bits) = bits.collect::<Option<Vec<_>>>() else {
                return Self::Variable(name.to_owned());
            };
            if bits.contains(&Trit::High) {
                return Self::Fails;
            }
        }
        Self::Maps
    }
}

/// The name of an op inside a template, seen from the cell that the template replaces.
pub(in crate::passes) fn name_inside(cell: &str, name: &str) -> String {
    let name = name
        .strip_prefix(TEMPLATE_INSTANCE)
        .and_then(|name| name.strip_prefix('.'))
        .unwrap_or(name);
    match name.split_once(REPLACE) {
        Some((_, suffix)) => format!("{cell}{suffix}"),
        None => format!("{cell}.{name}"),
    }
}
