//! The cell timing of the chip database that a cell takes.

use crate::chipdb::SpeedGradePod;
use crate::common::{IdString, TimingPortClass};
use crate::netlist::{CellId, CellInfo};

use super::Context;

/// The attribute names the timing variants that together time the cell, with spaces between
/// them. An empty one leaves the cell untimed. A cell without it has the timing of its type.
const TIMING_VARIANTS: &str = "TIMING_VARIANTS";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "The chip database has no timing variant `{variant}`, which the attribute TIMING_VARIANTS of \
     cell {cell} names. Generate the chip database again, or synthesise the design with the \
     technology that belongs to it"
)]
pub struct MissingTimingVariant {
    pub cell: String,
    pub variant: String,
}

impl Context {
    /// The indices of the cell types that together time `cell`. A cell without timing has none.
    pub fn cell_timing_types(
        &self,
        speed_grade: &SpeedGradePod,
        cell: &CellInfo,
    ) -> Result<Vec<usize>, MissingTimingVariant> {
        let chipdb = self.chipdb();
        let Some(variants) = cell.attrs.get(&self.id(TIMING_VARIANTS)) else {
            let cell_type = self.resolve_bucket(cell.cell_type).index();
            let own = chipdb.cell_timing_index(speed_grade, cell_type);
            return Ok(own.into_iter().collect());
        };
        let variants = variants.as_str();
        let indices = variants.split_whitespace().map(|variant| {
            chipdb
                .constid_for_name(variant)
                .and_then(|name| chipdb.cell_timing_index(speed_grade, name))
                .ok_or_else(|| MissingTimingVariant {
                    cell: self.name_of(cell.name).to_owned(),
                    variant: variant.to_owned(),
                })
        });
        indices.collect()
    }

    /// Fails for a cell that names a timing variant that the chip database does not have.
    pub fn check_timing_variants(&self) -> Result<(), MissingTimingVariant> {
        let Some(speed_grade) = self.speed_grade() else {
            return Ok(());
        };
        let mut cells = self.design.iter_alive_cells();
        cells.try_for_each(|(_, cell)| self.cell_timing_types(speed_grade, cell).map(drop))
    }

    /// `getPortTimingClass` without the clock count. Untimed ports, or no speed grade, give
    /// `Ignore` so `get_net_metric` skips the net instead of costing it at zero slack.
    pub fn port_timing_class(&self, cell: CellId, port: IdString) -> TimingPortClass {
        let Some(speed_grade) = self.speed_grade() else {
            return TimingPortClass::Ignore;
        };
        let info = self.design.cell(cell);
        let Some(port_info) = info.ports().get(&port) else {
            return TimingPortClass::Ignore;
        };
        let types = self
            .cell_timing_types(speed_grade, info)
            .unwrap_or_else(|error| panic!("{error}"));
        let chipdb = self.chipdb();
        let classes = types.into_iter().map(|type_idx| {
            chipdb.port_timing_class(speed_grade, type_idx, port.index(), port_info.port_type())
        });
        classes
            .max_by_key(|class| match class {
                TimingPortClass::Ignore => 0,
                TimingPortClass::Combinational => 1,
                TimingPortClass::RegisterInput | TimingPortClass::RegisterOutput => 2,
                TimingPortClass::ClockInput | TimingPortClass::GenClock => 3,
            })
            .unwrap_or(TimingPortClass::Ignore)
    }
}
