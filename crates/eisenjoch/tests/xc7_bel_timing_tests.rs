//! The delays that the analysis has for the BELs of xc7, against values read from the
//! `artix7/timings` SDF files of prjxray-db.

mod common;

use std::collections::BTreeSet;

use common::{add_cell, delays_of_the_cell, name_timing_variants, repo_file};
use eisenjoch::chipdb::ChipDb;
use eisenjoch::common::DelayT;
use eisenjoch::context::Context;
use eisenjoch::netlist::PortType;
use eisenjoch::sta::DelayBounds;
use rstest::rstest;
use Arc::{Check, Delay};

#[derive(Debug, Clone, Copy)]
enum Arc {
    /// From a pin to an output, with the early and the late delay.
    Delay(&'static str, &'static str, DelayT, DelayT),
    /// From a clock to an input, with the setup and the hold.
    Check(&'static str, &'static str, DelayT, DelayT),
}

const PRODUCT_WITH_REGISTERED_OUTPUT: &str =
    "DSP48E1_AREG_1_A_INPUT_DIRECT DSP48E1_PREG_1 DSP48E1_BREG_0_B_INPUT_DIRECT_MREG_0_PREG_1_USE_MULT_MULTIPLY_USE_PATTERN_DETECT_NO_PATDET";

#[rstest]
#[case::flip_flop("SLICE_FFX", "SLICE_FFX", &[
    Delay("CK", "Q", 99, 362),
    Check("CK", "D", -45, 262),
    Check("CK", "CE", 109, -5),
    Check("CK", "SR", 404, -232),
])]
#[case::lut("SLICE_LUTX", "SLICE_LUTX", &[Delay("A1", "O6", 45, 124), Delay("A1", "O5", 44, 156)])]
#[case::lut_ram_64("SLICE_LUTX", "LUT_OR_MEM6LRAM", &[
    Delay("CLK", "O6", 340, 1163),
    Delay("A1", "O6", 45, 124),
    Check("CLK", "DI1", 461, 192),
    Check("CLK", "WA1", 184, 728),
    Check("CLK", "WE", 654, 10),
])]
#[case::lut_ram_32("SLICE_LUTX", "LUT_OR_MEM5LRAM", &[
    Delay("CLK", "O5", 344, 1190),
    Delay("A1", "O5", 44, 156),
    Check("CLK", "DI1", 311, 192),
    Check("CLK", "WA1", 184, 728),
])]
#[case::shift_register("SLICE_LUTX", "LUT_OR_MEM6SHFREG", &[
    Delay("CLK", "O6", 436, 1472),
    Delay("CLK", "MC31", 285, 1114),
    Check("CLK", "DI1", 170, 269),
    Check("CLK", "WE", 638, 14),
])]
#[case::f7_mux("SELMUX2_1", "F7MUX", &[
    Delay("0", "OUT", 53, 219),
    Delay("1", "OUT", 54, 225),
    Delay("S0", "OUT", 85, 314),
])]
#[case::f8_mux("SELMUX2_1", "F8MUX", &[
    Delay("0", "OUT", 22, 104),
    Delay("1", "OUT", 19, 94),
    Delay("S0", "OUT", 80, 283),
])]
#[case::both_muxes("SELMUX2_1", "F7MUX F8MUX", &[Delay("0", "OUT", 22, 219)])]
#[case::both_lut_rams("SLICE_LUTX", "LUT_OR_MEM5LRAM LUT_OR_MEM6LRAM", &[
    Check("CLK", "DI1", 461, 192),
])]
#[case::carry("CARRY4", "CARRY4", &[
    Delay("CIN", "CO3", 39, 117),
    Delay("S0", "O0", 60, 228),
    Delay("DI0", "CO0", 84, 393),
])]
#[case::clock_buffer("BUFGCTRL", "BUFGCTRL", &[Delay("I0", "O", 26, 96), Delay("I1", "O", 26, 96)])]
#[case::dsp("DSP48E1_DSP48E1", PRODUCT_WITH_REGISTERED_OUTPUT, &[
    Check("CLK", "A0", 362, 139),
    Check("CLK", "B17", 3536, -959),
    Delay("CLK", "P47", 126, 434),
])]
#[case::dsp_without_registers(
    "DSP48E1_DSP48E1",
    "DSP48E1_BREG_0_B_INPUT_DIRECT_MREG_0_PREG_0_USE_MULT_MULTIPLY",
    &[Delay("B0", "P0", 571, 3656)]
)]
#[case::block_ram_18(
    "RAMB18E1_RAMB18E1",
    "RAMB18E1_CONTROL RAMB18E1_WRITE_A_READ_FIRST RAMB18E1_READ_A_DOA_REG_0",
    &[
        Check("CLKARDCLK", "ADDRARDADDR0", 566, 360),
        Check("CLKARDCLK", "DIADI0", 241, 405),
        Delay("CLKARDCLK", "DOADO0", 585, 2454),
    ]
)]
#[case::block_ram_36(
    "RAMB36E1_RAMB36E1",
    "RAMB36E1_CONTROL RAMB36E1_WRITE_SDP_WRITE_FIRST RAMB36E1_READ_B_DOB_REG_1",
    &[
        Check("CLKBWRCLKU", "WEBWEL0", 532, 197),
        Check("CLKBWRCLKU", "DIADI0", 737, 667),
        Delay("CLKBWRCLKU", "DOBDO0", 204, 882),
    ]
)]
#[ignore = "needs chip_database/chipdb-xc7a100t.bin from chip_database.gen_xilinx"]
fn a_bel_has_the_delays_of_the_sdf_files(
    #[case] bel_type: &str,
    #[case] variants: &str,
    #[case] arcs: &[Arc],
) {
    let chipdb = ChipDb::load(&repo_file("chip_database/chipdb-xc7a100t.bin"));
    let mut ctx = Context::new(chipdb.expect("the database loads"));
    let cell = add_cell(&mut ctx, "cell", bel_type);
    let ports: BTreeSet<(&str, bool)> = arcs
        .iter()
        .flat_map(|arc| match *arc {
            Delay(from, to, ..) => [(from, false), (to, true)],
            Check(clock, data, ..) => [(clock, false), (data, false)],
        })
        .collect();
    for (port, is_output) in ports {
        let direction = if is_output {
            PortType::Out
        } else {
            PortType::In
        };
        let port = ctx.id(port);
        ctx.design.cell_edit(cell).add_port(port, direction);
    }
    name_timing_variants(&mut ctx, cell, variants);

    let delays = delays_of_the_cell(&ctx);

    for arc in arcs {
        match *arc {
            Delay(from, to, early_ps, late_ps) => {
                let mut paths = delays.iopaths.iter();
                let found = paths.find(|path| (&path.from[..], &path.to[..]) == (from, to));
                let expected = DelayBounds { early_ps, late_ps };
                assert_eq!(found.map(|path| path.delay), Some(expected), "{arc:?}");
            }
            Check(clock, data, setup_ps, hold_ps) => {
                let mut checks = delays.checks.iter();
                let found =
                    checks.find(|check| (&check.clock[..], &check.data[..]) == (clock, data));
                let found = found.map(|check| (check.setup_ps, check.hold_ps));
                assert_eq!(found, Some((setup_ps, hold_ps)), "{arc:?}");
            }
        }
    }
}
