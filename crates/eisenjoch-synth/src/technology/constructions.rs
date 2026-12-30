use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use super::attributes::Role;
use super::{MapFile, ModuleHeader, TechnologyError, TechnologyMap};

/// Marks the inputs of a function file whose bits at one place can change places.
pub(super) const SYMMETRIC: &str = "symmetric";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConstructionEntry {
    function: PathBuf,
    maps: Vec<PathBuf>,
}

impl ConstructionEntry {
    pub(super) fn files(&self) -> impl Iterator<Item = &Path> {
        let files = std::iter::once(&self.function).chain(&self.maps);
        files.map(PathBuf::as_path)
    }
}

/// A parameter of a map file that the pass sets, next to those of the function file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Fact {
    /// The numbers of the nets at an input.
    Nets(String),
    /// Whether something reads an output.
    Needs(String),
    /// The inputs of the largest LUT that costs no more for each input than a smaller one.
    LutInputs,
    /// The cells in the longest chain of a described cell, or 0 without its BELs.
    Chain(String),
}

/// The operators that a technology builds from map files, and these files.
#[derive(Debug)]
pub(crate) struct Constructions {
    functions: Vec<MapFile>,
    maps: TechnologyMap,
    /// Files with modules that the map files share.
    helpers: Vec<MapFile>,
}

impl Constructions {
    pub(super) fn read(
        directory: &Path,
        entries: &BTreeMap<String, ConstructionEntry>,
        helpers: &[PathBuf],
        chained: &[&str],
    ) -> Result<Self, TechnologyError> {
        let read =
            |file: &PathBuf, role| MapFile::read(directory.join(file), BTreeMap::new(), role);
        let mut functions = Vec::new();
        let mut files = Vec::new();
        for entry in entries.values() {
            let function = read(&entry.function, Role::Operator)?;
            let [operator] = &function.modules[..] else {
                return Err(TechnologyError::OperatorFile {
                    path: function.path,
                    modules: function.modules.len(),
                });
            };
            for map in &entry.maps {
                let map = read(map, Role::Map)?;
                check(&map, operator, chained)?;
                files.push(map);
            }
            functions.push(function);
        }
        let mut maps = TechnologyMap::new(files, None)?;
        let operators: Vec<_> = functions.iter().flat_map(|file| &file.modules).collect();
        maps.templates.retain(|template| {
            let mut operators = operators.iter();
            operators.any(|operator| operator.name == template.header.name)
        });
        let helpers = helpers.iter().map(|file| read(file, Role::Map));
        Ok(Self {
            maps,
            helpers: helpers.collect::<Result<_, _>>()?,
            functions,
        })
    }

    pub(crate) fn operator(&self, name: &str) -> Option<&ModuleHeader> {
        let mut functions = self.functions.iter().flat_map(|file| &file.modules);
        functions.find(|header| header.name == name)
    }

    pub(crate) fn symmetric_ports(&self, operator: &str) -> impl Iterator<Item = &str> {
        let operator = self.operator(operator).into_iter();
        operator.flat_map(|header| header.ports_with(SYMMETRIC))
    }

    pub(crate) fn maps(&self) -> &TechnologyMap {
        &self.maps
    }

    /// The files as sv-elab reads them, where the operators and the `chained`
    /// ones of the `cells` have no bodies.
    pub(crate) fn texts(&self, cells: &TechnologyMap, chained: &[&str]) -> Vec<String> {
        let files = self.functions.iter().chain(&cells.files);
        let modules = files.flat_map(|file| file.modules.iter().map(move |header| (file, header)));
        let black_boxes = modules.filter(|(_, header)| {
            let name = header.name.as_str();
            chained.contains(&name) || self.operator(name).is_some()
        });
        let black_boxes = black_boxes.map(|(file, header)| file.black_box(header));
        let helpers = self.helpers.iter();
        let helpers = helpers.map(|file| file.text_with_names(std::iter::empty()));
        let texts = black_boxes.chain(helpers);
        texts.chain(self.maps.texts()).collect()
    }
}

/// Finds what a map file lacks to take the place of `operator`.
fn check(map: &MapFile, operator: &ModuleHeader, chained: &[&str]) -> Result<(), TechnologyError> {
    let error = |fault| TechnologyError::Construction {
        path: map.path.clone(),
        operator: operator.name.clone(),
        fault,
    };
    let mut modules = map.modules.iter();
    let Some(module) = modules.find(|module| module.name == operator.name) else {
        return Err(error(format!(
            "It has no module `{}`. Add it, or remove the file from the manifest.",
            operator.name
        )));
    };
    for port in &module.ports {
        let name = &port.name;
        let Some(known) = operator.port(name) else {
            return Err(error(format!(
                "The function file has no port `{name}`. Remove it from the map file."
            )));
        };
        if port.shape != known.shape {
            return Err(error(format!(
                "Its port `{name}` differs from the one of the function file. Give it the same \
                 direction and range in the port list."
            )));
        }
    }
    let inputs = operator.ports.iter();
    let mut inputs = inputs.filter(|port| port.shape.starts_with("input"));
    if let Some(input) = inputs.find(|input| module.port(&input.name).is_none()) {
        return Err(error(format!(
            "It lacks the input `{}` of the function file. Add it.",
            input.name
        )));
    }
    let mut parameters = module.parameters.iter();
    let is_known = |name: &str| match Fact::read(name, operator) {
        Some(Fact::Chain(cell)) => chained.contains(&&*cell),
        fact => fact.is_some(),
    };
    let unknown = parameters.find(|name| !operator.parameters.contains(name) && !is_known(name));
    if let Some(name) = unknown {
        return Err(error(format!(
            "Nothing sets its parameter `{name}`. Take one of the function file, or \
             `NETS_<input>`, `NEEDS_<output>`, `LUT_INPUTS` or `CHAIN_<cell>` for a cell with a \
             chain, or make it a `localparam`."
        )));
    }
    let mut parameters = operator.parameters.iter();
    match parameters.find(|name| !module.parameters.contains(name)) {
        Some(name) => Err(error(format!(
            "It lacks the parameter `{name}` of the function file. Add it."
        ))),
        None => Ok(()),
    }
}

impl Fact {
    /// `None` for a name that says nothing about an instance of `operator`.
    pub(crate) fn read(name: &str, operator: &ModuleHeader) -> Option<Self> {
        if name == "LUT_INPUTS" {
            return Some(Self::LutInputs);
        }
        if let Some(cell) = name.strip_prefix("CHAIN_") {
            return Some(Self::Chain(format!("${cell}")));
        }
        let port = |prefix| {
            let port = name.strip_prefix(prefix)?;
            operator.port(port).map(|port| port.name.clone())
        };
        let nets = port("NETS_").map(Self::Nets);
        nets.or_else(|| port("NEEDS_").map(Self::Needs))
    }
}
