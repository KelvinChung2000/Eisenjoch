mod common;

use std::fs;
use std::iter::repeat_n;
use std::path::Path;
use std::sync::Arc;

use circt_ir::{
    Blocks, Capacity, Extent, Picoseconds, Sites, TargetCosts, Technology, TechnologyCosts,
};
use common::{circt, costs_in, technology_in, FABULOUS, XC7};
use rstest::rstest;
use tempfile::TempDir;

const COMPLETE: &str = "tests/technologies/small-multiplier";
const NO_MULTIPLIER: &str = "tests/technologies/logic-only";

#[rstest]
#[case::both(8, 3, Ok((Sites(4), 3)))]
#[case::no_dsp(8, 0, Ok((Sites(4), 0)))]
#[case::no_lut(0, 3, Err("The device has no `SLICE_LUTX`"))]
fn capacity_comes_from_the_bels(
    #[case] half_luts: usize,
    #[case] dsps: usize,
    #[case] expected: Result<(Sites, u64), &str>,
) {
    let bels = repeat_n("SLICE_LUTX", half_luts)
        .chain(repeat_n("DSP48E1_DSP48E1", dsps))
        .chain(["CARRY4"]);
    let capacity = technology_in(XC7).capacity(bels);
    match (capacity, expected) {
        (Ok(capacity), Ok(expected)) => {
            assert_eq!((capacity.sites(), capacity.blocks().total()), expected);
        }
        (Err(error), Err(expected)) => {
            let message = error.to_string();
            assert!(message.contains(expected), "{message}");
        }
        (capacity, _) => panic!("{capacity:?} instead of {expected:?}"),
    }
}

#[rstest]
#[case::unsigned(Extent::unsigned(24), Extent::unsigned(17), 41, Some(1))]
#[case::signed(Extent::signed(25), Extent::signed(18), 43, Some(1))]
#[case::mixed(Extent::signed(25), Extent::unsigned(18), 43, Some(2))]
#[case::no_sign_bit_left(Extent::unsigned(25), Extent::unsigned(18), 43, Some(4))]
#[case::unused_top_tile(Extent::unsigned(32), Extent::unsigned(32), 32, Some(3))]
#[case::all_tiles(Extent::unsigned(32), Extent::unsigned(32), 64, Some(4))]
#[case::narrow_product(Extent::unsigned(4), Extent::unsigned(4), 8, None)]
#[case::one_bit(Extent::unsigned(16), Extent::unsigned(1), 17, None)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn multiplier_tiles_match_yosys(
    #[case] left: Extent,
    #[case] right: Extent,
    #[case] width: u32,
    #[case] dsps: Option<u64>,
) {
    let multiplier = costs_in(XC7).multiplier(left, right, width);
    assert_eq!(multiplier.map(|form| form.cost.blocks.total()), dsps);
}

#[rstest]
#[case::cells_with_a_wide_port(XC7, Some(1))]
#[case::cells_of_8_by_8(FABULOUS, Some(4))]
#[case::largest_of_several_cells("tests/technologies/several-multipliers", Some(1))]
#[case::no_multiplier(NO_MULTIPLIER, None)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_multiplier_takes_the_cells_of_the_technology(
    #[case] technology: &str,
    #[case] dsps: Option<u64>,
) {
    let word = Extent::unsigned(16);
    let multiplier = costs_in(technology).multiplier(word, word, 32);
    assert_eq!(multiplier.map(|form| form.cost.blocks.total()), dsps);
}

#[rstest]
#[case::xc7(XC7, [16, 16], [1928, 2384])]
#[case::fabulous(FABULOUS, [17, 33], [10_000, 13_200])]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn sums_cost_what_the_mapping_makes_of_them(
    #[case] technology: &str,
    #[case] sites_of_16_bits: [u64; 2],
    #[case] delays: [u64; 2],
) {
    let costs = costs_in(technology);
    let [adder, subtractor] = [costs.adder(16), costs.subtractor(16)].map(|cost| cost.sites);
    assert_eq!([adder, subtractor], sites_of_16_bits.map(Sites));
    let measured = [16, 32].map(|width| costs.adder(width).delay.total());
    assert_eq!(measured, delays.map(Picoseconds));
}

/// Makes a copy of a technology without the table `[<name>]` of its manifest.
fn copy_without(table: &str) -> TempDir {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(COMPLETE);
    let copy = tempfile::tempdir().unwrap();
    fs::create_dir(copy.path().join("cells")).unwrap();
    for directory in ["", "cells"] {
        for entry in fs::read_dir(source.join(directory)).unwrap() {
            let entry = entry.unwrap();
            if entry.path().is_file() {
                let to = copy.path().join(directory).join(entry.file_name());
                fs::copy(entry.path(), to).unwrap();
            }
        }
    }
    let path = copy.path().join("technology.toml");
    let manifest = fs::read_to_string(&path).unwrap();
    let header = format!("[{table}]\n");
    let kept = manifest
        .split("\n\n")
        .filter(|part| !part.starts_with(&header));
    fs::write(&path, kept.collect::<Vec<_>>().join("\n\n")).unwrap();
    copy
}

#[rstest]
#[case::carry_chain("descriptions.adder", "describes no cell with a `chain` that adds")]
#[case::flip_flop("descriptions.flip_flop", "needs a flip-flop")]
#[case::delays("timing.cells.SB_DFF", "Cell `SB_DFF` has no timing")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_technology_without_what_the_costs_need_is_an_error(
    #[case] table: &str,
    #[case] expected: &str,
) {
    let capacity = Capacity::new(Sites(1), Blocks::NONE).unwrap();
    let directory = copy_without(table);
    let technology = Arc::new(Technology::load(directory.path()).unwrap());
    let costs = TechnologyCosts::measure(circt(), &technology, capacity);
    let error = costs.err().unwrap().to_string();
    assert!(error.contains(expected), "{error}");
}
