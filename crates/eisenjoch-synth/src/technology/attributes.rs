use std::path::Path;

use super::constructions::SYMMETRIC;
use super::known_cell::{CLOCK_DRIVER, CLOCK_SINK, EXTERNAL_PIN};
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
/// The delay in ps of a net of general wires, on the largest LUT cell.
pub(super) const NET_DELAY: &str = "net_delay";
/// The delay in ps of such a net in the cover of the logic, if it is another one.
pub(super) const COVER_NET_DELAY: &str = "cover_net_delay";
/// The delay in ps of each path through a cell in the cover of the logic.
pub(super) const COVER_DELAY: &str = "cover_delay";
/// A port that dedicated wires connect to a neighbour. On a black box, the value is the pin
/// of the BEL.
pub(crate) const CHAIN_IN: &str = "chain_in";
pub(crate) const CHAIN_OUT: &str = "chain_out";
/// An input that dedicated wires reach, so that its net has no delay.
pub(super) const DEDICATED: &str = "dedicated";
/// The most inputs of a LUT that gives its signal to the pins of a port without a net.
pub(super) const LUT_INPUTS: &str = "lut_inputs";

/// What a technology uses a Verilog file for, which decides the attributes in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    BlackBoxes,
    Function,
    /// The function of an operator that map files build.
    Operator,
    Map,
}

impl Role {
    fn of_modules(self) -> &'static [&'static str] {
        match self {
            Self::BlackBoxes => &[
                AREA,
                BEL,
                BELS,
                "blackbox",
                COVER_DELAY,
                COVER_NET_DELAY,
                LUT_PIN,
                NET_DELAY,
            ],
            Self::Function | Self::Operator => &[],
            Self::Map => &["techmap_celltype"],
        }
    }

    fn of_ports(self) -> &'static [&'static str] {
        match self {
            Self::BlackBoxes => &[
                CHAIN_IN,
                CHAIN_OUT,
                CLOCK_DRIVER,
                CLOCK_SINK,
                DEDICATED,
                EXTERNAL_PIN,
                LUT_INPUTS,
            ],
            Self::Function => &[CHAIN_IN, CHAIN_OUT],
            Self::Operator => &[SYMMETRIC],
            Self::Map => &["force_downto"],
        }
    }

    /// What an error says about a value of a port attribute that must have none.
    fn reason_against_a_value(self, attribute: &str) -> Option<&'static str> {
        match self {
            Self::BlackBoxes if attribute == DEDICATED => {
                Some("no value, because it only marks the port")
            }
            Self::Function => Some("no value, because the cell file names the pin"),
            Self::Operator => Some("no value, because it only marks the port"),
            Self::BlackBoxes | Self::Map => None,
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
                let valued = attributes.find_map(|attribute| {
                    attribute.value.as_ref()?;
                    let expected = self.reason_against_a_value(&attribute.name)?;
                    Some((attribute, expected))
                });
                if let Some((attribute, expected)) = valued {
                    return Err(TechnologyError::AttributeValue {
                        path: path.to_owned(),
                        line: attribute.line,
                        module: module.name.clone(),
                        attribute: attribute.name.clone(),
                        expected,
                    });
                }
            }
        }
        Ok(())
    }
}
