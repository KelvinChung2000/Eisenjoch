//! The xc7 slice LUT model of upstream `xilinx_place.cc`. A `SLICE_LUTX` reads its
//! write-port pins only as DRAM or SRL, which `X_LUT_AS_DRAM` and `X_LUT_AS_SRL` mark.

use crate::common::IdString;
use crate::context::Context;
use crate::netlist::CellId;

pub(crate) const LUT_CELL_TYPE: &str = "SLICE_LUTX";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum LutPin {
    Input,
    WritePort,
    Output,
}

impl LutPin {
    pub(crate) fn of(name: &str) -> Self {
        match name {
            "A1" | "A2" | "A3" | "A4" | "A5" | "A6" => Self::Input,
            "CLK" | "WE" | "DI1" | "DI2" | "WA1" | "WA2" | "WA3" | "WA4" | "WA5" | "WA6"
            | "WA7" | "WA8" => Self::WritePort,
            "O6" | "O5" | "MC31" => Self::Output,
            other => panic!("{other} is not a pin of a Himbächel xilinx SLICE_LUTX BEL"),
        }
    }
}

pub(crate) struct LutModes {
    as_dram: IdString,
    as_srl: IdString,
}

impl LutModes {
    pub(crate) fn new(ctx: &Context) -> Self {
        Self {
            as_dram: ctx.id("X_LUT_AS_DRAM"),
            as_srl: ctx.id("X_LUT_AS_SRL"),
        }
    }

    pub(crate) fn uses_write_port(&self, ctx: &Context, cell: CellId) -> bool {
        let attrs = &ctx.design.cell(cell).attrs;
        attrs.contains_key(&self.as_dram) || attrs.contains_key(&self.as_srl)
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::input("A6", LutPin::Input)]
    #[case::write_address("WA8", LutPin::WritePort)]
    #[case::write_clock("CLK", LutPin::WritePort)]
    #[case::cascade("MC31", LutPin::Output)]
    #[case::fractured_output("O5", LutPin::Output)]
    fn lut_pin_roles(#[case] name: &str, #[case] role: LutPin) {
        assert_eq!(LutPin::of(name), role);
    }
}
