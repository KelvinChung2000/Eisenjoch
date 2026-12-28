use std::path::Path;

use super::map_file::{Attribute, ModuleHeader};
use super::template::ATTRIBUTES as TECHMAP;
use super::TechnologyError;

/// The LUT sites that a cell takes, in the unit of the LUT areas.
pub(super) const AREA: &str = "area";
/// The type of BEL that holds the cell, and the number of these BELs.
pub(super) const BEL: &str = "bel";
pub(super) const BELS: &str = "bels";
/// The pin of the LUT BELs that can hold the cell, if not all of them can.
pub(super) const LUT_PIN: &str = "lut_pin";
/// A port that dedicated wires connect to a neighbour. On a black box, the value is the pin
/// of the BEL.
pub(crate) const CHAIN_IN: &str = "chain_in";
pub(crate) const CHAIN_OUT: &str = "chain_out";

/// What a technology uses a Verilog file for, which decides the attributes in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    BlackBoxes,
    Function,
    Map,
}

impl Role {
    fn of_modules(self) -> &'static [&'static str] {
        match self {
            Self::BlackBoxes => &[AREA, BEL, BELS, "blackbox", LUT_PIN],
            Self::Function => &[],
            Self::Map => &["techmap_celltype"],
        }
    }

    fn of_ports(self) -> &'static [&'static str] {
        match self {
            Self::BlackBoxes => &[
                CHAIN_IN,
                CHAIN_OUT,
                "clkbuf_driver",
                "clkbuf_sink",
                "iopad_external_pin",
            ],
            Self::Function => &[CHAIN_IN, CHAIN_OUT],
            Self::Map => &["force_downto"],
        }
    }

    /// Finds an attribute that a file with this role cannot have. Verilog tools ignore one
    /// that they do not know. The templates check the ones for `techmap`.
    pub(super) fn check(
        self,
        path: &Path,
        modules: &[ModuleHeader],
    ) -> Result<(), TechnologyError> {
        let is_unknown = |attribute: &&Attribute, known: &[&str]| {
            let is_of_techmap = self == Self::Map && attribute.name.starts_with(TECHMAP);
            !is_of_techmap && !known.contains(&attribute.name.as_str())
        };
        for module in modules {
            let error = |attribute: &Attribute, known: &[&str], place: String| {
                Err(TechnologyError::UnknownAttribute {
                    path: path.to_owned(),
                    line: attribute.line,
                    place,
                    attribute: attribute.name.clone(),
                    known: match known {
                        [] => "Remove it.".to_owned(),
                        known => format!("Remove it, or name one of `{}`.", known.join("`, `")),
                    },
                })
            };
            let known = self.of_modules();
            let mut attributes = module.attributes.iter();
            if let Some(unknown) = attributes.find(|attribute| is_unknown(attribute, known)) {
                return error(unknown, known, format!("Module `{}`", module.name));
            }
            let known = self.of_ports();
            for port in &module.ports {
                let mut attributes = port.attributes.iter();
                if let Some(unknown) = attributes.find(|attribute| is_unknown(attribute, known)) {
                    let place = format!("Port `{}` of module `{}`", port.name, module.name);
                    return error(unknown, known, place);
                }
                let mut attributes = port.attributes.iter();
                let valued = attributes.find(|attribute| attribute.value.is_some());
                if let (Self::Function, Some(attribute)) = (self, valued) {
                    return Err(TechnologyError::AttributeValue {
                        path: path.to_owned(),
                        line: attribute.line,
                        module: module.name.clone(),
                        attribute: attribute.name.clone(),
                        expected: "no value, because the cell file names the pin",
                    });
                }
            }
        }
        Ok(())
    }
}
