use std::fmt::Write as _;
use std::path::PathBuf;

use tempfile::TempDir;

use super::CellKey;
use crate::cell::Setting;
use crate::netlist::{Netlist, NetlistModule, Trit};
use crate::register_type::RegisterType;
use crate::sv_elab;
use crate::technology::template::{port_of, Template, FAIL, REMOVE_INIT, REPLACE};
use crate::technology::{MapFile, Technology, TechnologyMap};
use crate::{Error, VerilogSources};

const GENERIC_CELLS: &str = include_str!("generic.v");
const TOP: &str = "eisenjoch_cells";
/// The instance of the template in the module that stands for a cell.
const TEMPLATE_INSTANCE: &str = "cell_";

/// The files of a map as slang reads them. Each template has a name of its own, so
/// that a template can instantiate the generic cell that it or another one maps.
pub(super) struct Sources {
    directory: TempDir,
    files: Vec<PathBuf>,
}

impl Sources {
    pub(super) fn new(technology: &Technology, map: &TechnologyMap) -> std::io::Result<Self> {
        let mut sources = Self {
            directory: tempfile::tempdir()?,
            files: Vec::new(),
        };
        let registers: String = RegisterType::all()
            .map(|kind| (kind, kind.to_string()))
            .filter(|(_, name)| map.files.iter().any(|file| file.text.contains(name)))
            .map(|(kind, name)| {
                let pins = kind.pins().into_iter().map(|pin| pin.name());
                let pins: Vec<_> = pins.collect();
                let (pins, output) = (pins.join(", "), RegisterType::OUTPUT);
                format!(
                    "(* blackbox *) module \\{name} (input {pins}, output {output}); endmodule\n"
                )
            })
            .collect();
        sources.add("generic.v", &format!("{GENERIC_CELLS}\n{registers}"))?;
        sources.add("cells.v", &technology.cells.text)?;
        for (index, file) in map.files.iter().enumerate() {
            let templates = map
                .templates
                .iter()
                .filter(|template| template.file == index);
            let text = with_names_of_templates(file, templates);
            sources.add(&format!("map_{index}.v"), &text)?;
        }
        Ok(sources)
    }

    fn add(&mut self, name: &str, text: &str) -> std::io::Result<()> {
        let path = self.directory.path().join(name);
        std::fs::write(&path, text)?;
        self.files.push(path);
        Ok(())
    }

    /// Elaborates each cell with the template that stands next to it. sv-elab appends
    /// the path of the instance to the name of a module that it keeps.
    pub(super) fn elaborate(&self, cells: &[(&CellKey, &Template)]) -> Result<Netlist, Error> {
        let mut text = String::new();
        let mut top = format!("module {TOP}();\n");
        for (index, (cell, template)) in cells.iter().enumerate() {
            text += &stand_in(&module_name(index), cell, template);
            writeln!(top, "  {} u{index}();", module_name(index)).expect("a String takes any text");
        }
        let path = self.directory.path().join("requests.v");
        std::fs::write(&path, format!("{text}{top}endmodule\n")).map_err(|source| {
            Error::Temporary {
                path: path.clone(),
                source,
            }
        })?;
        let files = self.files.iter().cloned().chain([path]).collect();
        let mut netlist = sv_elab::elaborate(&VerilogSources {
            files,
            top: TOP.to_owned(),
        })?;
        netlist.modules.retain(|module| module.name != TOP);
        for module in &mut netlist.modules {
            let name = module.name.split('$').next().unwrap_or_default();
            module.name = name.to_owned();
        }
        Ok(netlist)
    }
}

pub(super) fn module_name(index: usize) -> String {
    format!("eisenjoch_cell_{index}")
}

fn with_names_of_templates<'t>(
    file: &MapFile,
    templates: impl Iterator<Item = &'t Template>,
) -> String {
    let mut text = file.text.clone();
    let mut names: Vec<_> = templates
        .map(|template| (template.header.name_range.clone(), &template.symbol))
        .collect();
    names.sort_by_key(|(range, _)| std::cmp::Reverse(range.start));
    for (range, symbol) in names {
        text.replace_range(range, symbol);
    }
    let macros: String = (file.macros.iter())
        .map(|(name, value)| format!("`define {name} {value}\n"))
        .collect();
    format!("{macros}`line 1 \"{}\" 0\n{text}", file.path.display())
}

fn stand_in(name: &str, cell: &CellKey, template: &Template) -> String {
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

pub(super) fn literal(setting: &Setting) -> String {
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
pub(super) enum Verdict {
    Fails,
    /// The template takes over the initial values of the nets at these outputs.
    Maps {
        remove_init: Vec<String>,
    },
    /// This wire depends on an input of the cell.
    Variable(String),
}

impl Verdict {
    pub(super) fn of(module: &NetlistModule) -> Self {
        let mut remove_init = Vec::new();
        for signal in &module.signals {
            let name = signal.name.rsplit('.').next().unwrap_or(&signal.name);
            let port = port_of(name, REMOVE_INIT);
            if name != FAIL && port.is_none() {
                continue;
            }
            let bits = signal.bits.iter().map(|bit| module.constant(*bit));
            let Some(bits) = bits.collect::<Option<Vec<_>>>() else {
                return Self::Variable(name.to_owned());
            };
            if bits.contains(&Trit::High) {
                match port {
                    Some(port) => remove_init.push(port.to_owned()),
                    None => return Self::Fails,
                }
            }
        }
        Self::Maps { remove_init }
    }
}

/// The name of an op inside a template, seen from the cell that the template replaces.
pub(super) fn name_inside(cell: &str, name: &str) -> String {
    let name = name
        .strip_prefix(TEMPLATE_INSTANCE)
        .and_then(|name| name.strip_prefix('.'))
        .unwrap_or(name);
    match name.split_once(REPLACE) {
        Some((_, suffix)) => format!("{cell}{suffix}"),
        None => format!("{cell}.{name}"),
    }
}
