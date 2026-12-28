mod common;

use std::fs;
use std::sync::Arc;

use circt_ir::{Extent, Picoseconds, Read, Sites, TargetCosts, Technology, TechnologyCosts};
use common::fabric::{database, Bels};
use common::{circt, copy_with, costs_in, technology_in, FABULOUS, XC7};
use rstest::rstest;
use tempfile::TempDir;

const COMPLETE: &str = "tests/technologies/small-multiplier";
const NO_MULTIPLIER: &str = "tests/technologies/logic-only";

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

#[rstest]
#[case::one_block(XC7, (512, 32), Read::AfterClock, 1)]
#[case::two_blocks_side_by_side(XC7, (256, 72), Read::AfterClock, 2)]
#[case::four_blocks_in_depth(XC7, (4096, 16), Read::AfterClock, 4)]
#[case::lut_ram(XC7, (64, 32), Read::AfterClock, 0)]
#[case::no_block_reads_without_a_clock(XC7, (512, 32), Read::AfterAddress, 0)]
#[case::blocks_that_read_without_a_clock(FABULOUS, (64, 8), Read::AfterAddress, 4)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_memory_costs_the_blocks_that_hold_it(
    #[case] technology: &str,
    #[case] (depth, width): (u64, u32),
    #[case] read: Read,
    #[case] blocks: u64,
) {
    let cost = costs_in(technology).memory(depth, width, read);
    assert_eq!(cost.blocks.total(), blocks);
}

/// Makes a copy of a technology where `file` lacks the paragraph with `text`.
fn copy_without(file: &str, text: &str) -> TempDir {
    let copy = copy_with(COMPLETE, str::to_owned);
    let path = copy.path().join(file);
    let complete = fs::read_to_string(&path).unwrap();
    let parts = complete.split("\n\n");
    let kept = parts.filter(|part| !part.contains(text));
    fs::write(&path, kept.collect::<Vec<_>>().join("\n\n")).unwrap();
    copy
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_device_without_the_adder_is_an_error() {
    let bels = [Bels::new("LOGIC_CELL", 128), Bels::new("MULTIPLIER", 10)];
    let directory = copy_with(COMPLETE, |manifest| {
        manifest.replace("link = { bel = \"LOGIC_CELL\"", "link = { bel = \"CARRY\"")
    });
    let technology = Arc::new(Technology::load(directory.path()).unwrap());
    let device = technology.device(&database(&bels)).unwrap();
    let costs = TechnologyCosts::measure(circt(), &technology, device);
    let error = costs.err().unwrap().to_string();
    assert!(
        error.contains("the device has no `CARRY` BEL for `$adder`"),
        "{error}"
    );
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn costs_do_not_go_to_a_device_with_other_cells() {
    let bels = Bels::new("LOGIC_CELL", 128).linked("COUT", "CIN", 128);
    let device = technology_in(COMPLETE).device(&database(&[bels])).unwrap();
    let error = costs_in(COMPLETE)
        .with_device(device)
        .err()
        .unwrap()
        .to_string();
    assert!(error.contains("other cells of the technology"), "{error}");
}

#[rstest]
#[case::carry_chain(
    "technology.toml",
    "[cells.adder]",
    "describes no cell with a `chain` that adds"
)]
#[case::flip_flop("technology.toml", "[cells.flip_flop]", "needs a flip-flop")]
#[case::delays("timing.sdf", "(CELLTYPE \"SB_DFF\")", "Cell `SB_DFF` has no timing")]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_technology_without_what_the_costs_need_is_an_error(
    #[case] file: &str,
    #[case] text: &str,
    #[case] expected: &str,
) {
    let bels = Bels::new("LOGIC_CELL", 128).linked("COUT", "CIN", 128);
    let directory = copy_without(file, text);
    let technology = Arc::new(Technology::load(directory.path()).unwrap());
    let device = technology.device(&database(&[bels])).unwrap();
    let costs = TechnologyCosts::measure(circt(), &technology, device);
    let error = costs.err().unwrap().to_string();
    assert!(error.contains(expected), "{error}");
}
