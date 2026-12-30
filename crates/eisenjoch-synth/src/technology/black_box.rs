use std::collections::BTreeMap;

use super::attributes::{
    AREA, BEL, BELS, CHAIN_IN, CHAIN_OUT, COVER_DELAY, COVER_NET_DELAY, LUT_INPUTS, LUT_PIN,
    NET_DELAY,
};
use super::map_file::{Attribute, AttributeValue};
use super::{CellTiming, MapFile, ModuleHeader, NetDelays, TechnologyError};
use crate::target::Picoseconds;

/// The declared cells of a technology, with all that its files say about them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BlackBoxes<'t> {
    pub(crate) file: &'t MapFile,
    pub(crate) facts: &'t BTreeMap<String, BlackBox>,
    pub(crate) timing: &'t BTreeMap<String, CellTiming>,
}

/// The physical facts of a real cell, from the attributes in the cell file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct BlackBox {
    /// The LUT sites that the cell takes, in the unit of the LUT areas.
    pub(crate) area: f64,
    pub(crate) place: Option<Place>,
    /// The pin of the LUT BELs that can hold the cell, if not all of them can.
    pub(crate) lut_pin: Option<String>,
    /// The delays of a net of general wires, which only the largest LUT gives.
    pub(crate) net_delays: Option<NetDelays>,
    /// The delay of each path in the cover of the logic, if not the one in the SDF file.
    pub(crate) cover_delay: Option<Picoseconds>,
    /// The most inputs of a LUT in front of the pins of a port.
    pub(crate) lut_inputs: BTreeMap<String, usize>,
}

/// The BELs that hold a cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) bel: String,
    pub(crate) count: u64,
    /// The ports that dedicated wires connect to a neighbour, and the pins of the BEL.
    pub(crate) chain_inputs: BTreeMap<String, String>,
    pub(crate) chain_outputs: BTreeMap<String, String>,
}

/// The attributes of a cell or a port, with what an error says about their place.
struct Reader<'t> {
    file: &'t MapFile,
    cell: &'t str,
    attributes: &'t [Attribute],
}

impl BlackBox {
    pub(crate) fn all(file: &MapFile) -> Result<BTreeMap<String, Self>, TechnologyError> {
        let cells = file.modules.iter();
        let cells = cells.map(|header| Ok((header.name.clone(), Self::read(file, header)?)));
        cells.collect()
    }

    fn read(file: &MapFile, header: &ModuleHeader) -> Result<Self, TechnologyError> {
        let reader = Reader {
            file,
            cell: &header.name,
            attributes: &header.attributes,
        };
        let is_area = |area: &f64| area.is_finite() && *area >= 0.0;
        let area = reader.number(AREA, "a number of LUT areas, 0 or more", is_area)?;
        let area = area.unwrap_or(0.0);
        let lut_pin = reader.text(LUT_PIN, "the name of a pin in quotation marks")?;
        if lut_pin.is_some() && area == 0.0 {
            return Err(reader.incomplete(LUT_PIN, AREA));
        }
        let bel = reader.text(BEL, "the type of a BEL in quotation marks")?;
        let count = reader.number(BELS, "a number of BELs, 1 or more", |count| *count > 0)?;
        let [net_delay, cover_net_delay, cover_delay] = [NET_DELAY, COVER_NET_DELAY, COVER_DELAY]
            .map(|name| reader.number(name, "a delay in whole ps, 0 or more", |_| true));
        let net_delays = match (net_delay?, cover_net_delay?) {
            (None, None) => None,
            (None, Some(_)) => return Err(reader.incomplete(COVER_NET_DELAY, NET_DELAY)),
            (Some(general), in_cover) => Some(NetDelays {
                general: Picoseconds(general),
                in_cover: Picoseconds(in_cover.unwrap_or(general)),
            }),
        };
        let lut_inputs = reader.of_ports(header, |port| {
            let expected = "a number of inputs, 1 or more";
            port.number(LUT_INPUTS, expected, |inputs| *inputs > 0)
        })?;
        let chain_inputs = reader.pins(header, CHAIN_IN)?;
        let chain_outputs = reader.pins(header, CHAIN_OUT)?;
        let needs_bel = [
            (BELS, count.is_some()),
            (NET_DELAY, net_delays.is_some()),
            (CHAIN_IN, !chain_inputs.is_empty()),
            (CHAIN_OUT, !chain_outputs.is_empty()),
        ];
        let mut needs_bel = needs_bel.into_iter().filter(|(_, is_there)| *is_there);
        let place = match (bel, needs_bel.next()) {
            (Some(bel), _) => Some(Place {
                bel,
                count: count.unwrap_or(1),
                chain_inputs,
                chain_outputs,
            }),
            (None, Some((attribute, _))) => return Err(reader.incomplete(attribute, BEL)),
            (None, None) => None,
        };
        Ok(Self {
            area,
            place,
            lut_pin,
            net_delays,
            cover_delay: cover_delay?.map(Picoseconds),
            lut_inputs,
        })
    }
}

impl Reader<'_> {
    fn text(
        &self,
        name: &'static str,
        expected: &'static str,
    ) -> Result<Option<String>, TechnologyError> {
        let read = |value: &AttributeValue| match value {
            AttributeValue::Text(text) if !text.is_empty() => Some(text.clone()),
            _ => None,
        };
        self.value(name, expected, read)
    }

    fn number<T: std::str::FromStr>(
        &self,
        name: &'static str,
        expected: &'static str,
        accepts: impl Fn(&T) -> bool,
    ) -> Result<Option<T>, TechnologyError> {
        let read = |value: &AttributeValue| match value {
            AttributeValue::Expression(number) => number.parse().ok().filter(&accepts),
            AttributeValue::Text(_) => None,
        };
        self.value(name, expected, read)
    }

    fn value<T>(
        &self,
        name: &'static str,
        expected: &'static str,
        read: impl Fn(&AttributeValue) -> Option<T>,
    ) -> Result<Option<T>, TechnologyError> {
        let mut attributes = self.attributes.iter();
        let Some(attribute) = attributes.find(|attribute| attribute.name == name) else {
            return Ok(None);
        };
        let value = attribute.value.as_ref().and_then(read);
        let error = || TechnologyError::AttributeValue {
            path: self.file.path.clone(),
            line: attribute.line,
            module: self.cell.to_owned(),
            attribute: name.to_owned(),
            expected,
        };
        value.map(Some).ok_or_else(error)
    }

    /// The ports with an attribute that names a pin.
    fn pins(
        &self,
        header: &ModuleHeader,
        attribute: &'static str,
    ) -> Result<BTreeMap<String, String>, TechnologyError> {
        self.of_ports(header, |port| {
            port.text(attribute, "the name of a pin of the BEL in quotation marks")
        })
    }

    /// What `read` finds in the attributes of each port.
    fn of_ports<T>(
        &self,
        header: &ModuleHeader,
        read: impl Fn(&Reader<'_>) -> Result<Option<T>, TechnologyError>,
    ) -> Result<BTreeMap<String, T>, TechnologyError> {
        let values = header.ports.iter().map(|port| {
            let value = read(&Reader {
                attributes: &port.attributes,
                ..*self
            })?;
            Ok(value.map(|value| (port.name.clone(), value)))
        });
        values.filter_map(Result::transpose).collect()
    }

    fn incomplete(&self, attribute: &'static str, needed: &'static str) -> TechnologyError {
        TechnologyError::IncompleteCell {
            path: self.file.path.clone(),
            cell: self.cell.to_owned(),
            attribute,
            needed,
        }
    }
}
