use super::{MapFile, ModuleHeader, TechnologyError};

const CELL_TYPE_ATTRIBUTE: &str = "techmap_celltype";
const ATTRIBUTES: &str = "techmap_";
pub(crate) const REPLACE: &str = "_TECHMAP_REPLACE_";
pub(crate) const FAIL: &str = "_TECHMAP_FAIL_";
pub(crate) const REMOVE_INIT: &str = "_TECHMAP_REMOVEINIT_";
const CELL_TYPE: &str = "_TECHMAP_CELLTYPE_";
const CONSTANT_MASK: &str = "_TECHMAP_CONSTMSK_";
const CONSTANT_VALUE: &str = "_TECHMAP_CONSTVAL_";
const WIRE_INIT: &str = "_TECHMAP_WIREINIT_";

/// A parameter that the engine sets from the surroundings of the cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Special {
    CellType,
    /// Which bits of the port are constant.
    ConstantMask(String),
    ConstantValue(String),
    /// The initial value of the net at the port.
    WireInit(String),
}

/// A module of a map file that can take the place of a cell.
#[derive(Clone, Debug)]
pub(crate) struct Template {
    pub(crate) header: ModuleHeader,
    pub(crate) file: usize,
    /// The name that the module has during the elaboration. The cells inside the
    /// templates keep the names that the map files give them.
    pub(crate) symbol: String,
    pub(crate) specials: Vec<(String, Special)>,
    cell_types: Vec<glob::Pattern>,
}

impl Template {
    pub(super) fn all(files: &[MapFile]) -> Result<Vec<Self>, TechnologyError> {
        let modules = files.iter().enumerate();
        let modules = modules.flat_map(|(index, file)| {
            let modules = file.modules.iter();
            modules.map(move |header| (index, file, header))
        });
        let mut templates = modules
            .enumerate()
            .map(|(number, (index, file, header))| {
                Self::new(file, header).map(|(cell_types, specials)| Self {
                    header: header.clone(),
                    file: index,
                    symbol: format!("eisenjoch_template_{number}"),
                    specials,
                    cell_types,
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        templates.sort_by(|left, right| left.header.name.cmp(&right.header.name));
        Ok(templates)
    }

    fn new(
        file: &MapFile,
        header: &ModuleHeader,
    ) -> Result<(Vec<glob::Pattern>, Vec<(String, Special)>), TechnologyError> {
        let unsupported = |name: &str| TechnologyError::UnsupportedSpecial {
            path: file.path.clone(),
            module: header.name.clone(),
            name: name.to_owned(),
        };
        let mut patterns = header.name.as_str();
        for attribute in &header.attributes {
            match (attribute.name.as_str(), &attribute.text) {
                (CELL_TYPE_ATTRIBUTE, Some(text)) => patterns = text,
                (name, _) if name.starts_with(ATTRIBUTES) => return Err(unsupported(name)),
                _ => {}
            }
        }
        let cell_types = patterns
            .split_whitespace()
            .map(|pattern| glob::Pattern::new(pattern).map_err(|_| unsupported(pattern)))
            .collect::<Result<_, _>>()?;
        let mut specials = Vec::new();
        for name in &header.specials {
            let is_wire =
                name == FAIL || name.starts_with(REPLACE) || port_of(name, REMOVE_INIT).is_some();
            if !is_wire {
                let special = Special::read(name).ok_or_else(|| unsupported(name))?;
                specials.push((name.clone(), special));
            }
        }
        Ok((cell_types, specials))
    }

    pub(crate) fn maps(&self, cell_type: &str) -> bool {
        let mut patterns = self.cell_types.iter();
        patterns.any(|pattern| pattern.matches(cell_type))
    }
}

impl Special {
    fn read(name: &str) -> Option<Self> {
        let port = |prefix| port_of(name, prefix).map(str::to_owned);
        if name == CELL_TYPE {
            return Some(Self::CellType);
        }
        port(CONSTANT_MASK)
            .map(Self::ConstantMask)
            .or_else(|| port(CONSTANT_VALUE).map(Self::ConstantValue))
            .or_else(|| port(WIRE_INIT).map(Self::WireInit))
    }
}

/// The port that a name such as `_TECHMAP_CONSTMSK_A_` refers to.
pub(crate) fn port_of<'n>(name: &'n str, prefix: &str) -> Option<&'n str> {
    name.strip_prefix(prefix)?.strip_suffix('_')
}
