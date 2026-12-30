mod common;

use std::path::Path;
use std::sync::Arc;

use common::fabric::{database, Bels};
use common::{circt, copy_with, costs_in, technology_in, FABULOUS, XC7};
use eisenjoch_synth::{Extent, Picoseconds, Read, Sites, TargetCosts, Technology, TechnologyCosts};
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
#[case::fabulous(FABULOUS, [16, 33], [9800, 13_000])]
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

/// Makes a copy of a technology where `name` lacks the paragraph with `missing`.
fn copy_without(name: &str, missing: &str) -> TempDir {
    copy_with(COMPLETE, |file, text| {
        if file != name {
            return text;
        }
        let parts = text.split("\n\n");
        let kept = parts.filter(|part| !part.contains(missing));
        kept.collect::<Vec<_>>().join("\n\n")
    })
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_device_without_the_adder_is_an_error() {
    let bels = [Bels::new("LOGIC_CELL", 128), Bels::new("MULTIPLIER", 10)];
    let directory = copy_with(COMPLETE, |file, text| match file {
        "cells.v" => text.replacen("bel = \"LOGIC_CELL\"", "bel = \"CARRY\"", 1),
        _ => text,
    });
    let technology = Arc::new(Technology::load(directory.path()).unwrap());
    let device = technology.device(&database(&bels)).unwrap();
    let costs = TechnologyCosts::measure(circt(), &technology, device);
    let error = costs.err().unwrap().to_string();
    assert!(
        error.contains("The device has no `CARRY` BEL for `$adder`"),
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
#[case::sum("technology.toml", "[constructions.add]", "needs the operator `$add`")]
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

fn written(directory: &str) -> String {
    costs_in(directory).to_json(&technology_in(directory))
}

#[test]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn the_shipped_costs_are_those_of_the_technology() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join(XC7)
        .join("costs.json");
    let shipped = std::fs::read_to_string(&path).unwrap();
    assert!(
        shipped == written(XC7),
        "{path:?} is old. Write it again with `eisenjoch costs`."
    );
}

#[rstest]
#[case::same(None, |text: String| text, None)]
#[case::other_technology(None, |text: String| text.replace("\"technology\": \"", "\"technology\": \"0"), Some("files of the technology changed"))]
#[case::other_version(None, |text: String| text.replace("eisenjoch-synth ", "eisenjoch-synth 9."), Some("was written by eisenjoch-synth 9."))]
#[case::no_costs(None, |_: String| String::from("{}"), Some("does not hold costs"))]
#[case::other_device(
    Some(Bels::new("LOGIC_CELL", 128).linked("COUT", "CIN", 128)),
    |text: String| text,
    Some("has other cells of the technology")
)]
#[ignore = "requires CIRCT_ROOT with a CIRCT release and EISENJOCH_SV_ELAB"]
fn a_cost_file_holds_for_its_technology_and_device(
    #[case] bels: Option<Bels>,
    #[case] change: fn(String) -> String,
    #[case] expected: Option<&str>,
) {
    let technology = technology_in(COMPLETE);
    let device = match bels {
        Some(bels) => technology.device(&database(&[bels])).unwrap(),
        None => costs_in(COMPLETE).device().clone(),
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("costs.json");
    std::fs::write(&path, change(written(COMPLETE))).unwrap();
    let read = TechnologyCosts::read(&path, &technology, device);
    match (read, expected) {
        (Ok(costs), None) => assert_eq!(costs.to_json(&technology), written(COMPLETE)),
        (Err(error), Some(expected)) => {
            let error = error.to_string();
            assert!(error.contains(expected), "{error}");
        }
        (read, expected) => panic!("{:?} instead of {expected:?}", read.err()),
    }
}
